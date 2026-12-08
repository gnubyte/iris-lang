//! Action goals: a model drives a browser step by step; the runtime measures
//! the end state; the successful action trace is frozen and can be replayed
//! (with different inputs) without any model. If a replay stops working —
//! the site changed — the model is called back in to *heal* it from the
//! point of failure.

use crate::browser::Snapshot;
use crate::convert::{decode, shape_of, to_json};
use crate::goal::{self, eval_checks, eval_settings, fnv64, goal_frame, utc_timestamp, FrozenMode, Scoreboard, Settings};
use crate::interp::{Interp, R};
use crate::ir::GoalInfo;
use crate::json::{extract_json_lenient, quote, Json};
use crate::llm::{self, ChatMessage, LlmRequest};
use crate::types::Type;
use crate::value::Value;

const AGENT_SYSTEM: &str = "You operate a web browser to accomplish a goal. You see the current page as a list of elements with refs like @e7.\n\
Reply with exactly ONE JSON object and nothing else:\n\
  {\"tool\": \"fill\", \"ref\": \"@e3\", \"text\": \"...\"}      type into a text field (replaces its content)\n\
  {\"tool\": \"select\", \"ref\": \"@e5\", \"value\": \"...\"}   choose an option of a dropdown or radio group\n\
  {\"tool\": \"check\", \"ref\": \"@e9\", \"on\": true}        tick (true) or untick (false) a checkbox or radio button\n\
  {\"tool\": \"click\", \"ref\": \"@e7\"}                    click a button or link\n\
  {\"tool\": \"press\", \"key\": \"Enter\"}                  press a key\n\
  {\"tool\": \"goto\", \"url\": \"...\"}                     navigate to a URL\n\
  {\"tool\": \"wait\", \"seconds\": 1}                     wait for the page\n\
  {\"done\": true, \"result\": <value>}                  the goal is fully achieved\n\
Rules: one action per reply. Use only refs from the CURRENT PAGE listing. Enter values exactly as given in the inputs \
(same spelling, capitalisation and punctuation) unless the page demands another format. Fill every field the goal calls for \
before moving on. Do not say done before the final page is reached. \
The runtime measures the outcome against the listed checks and tells you precisely what is off.";

fn page_class(it: &Interp) -> u32 {
    it.prog.class_id("Page")
}

/// Inputs shown to the model and used for bindings: every non-Page parameter.
fn inputs_json(it: &Interp, goal: &GoalInfo, args: &[Value]) -> Json {
    let pc = page_class(it);
    Json::Obj(goal.params.iter().zip(args.iter()).filter(|(p, _)| p.ty != Type::class(pc)).map(|(p, a)| (p.name.clone(), to_json(a, &it.prog))).collect())
}

fn leaf_text(j: &Json) -> Option<String> {
    match j {
        Json::Str(s) => Some(s.clone()),
        Json::Int(i) => Some(i.to_string()),
        Json::Float(f) => Some(crate::value::fmt_float(*f)),
        Json::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Find the path of an input leaf whose text equals `value` (e.g. `user.email`).
fn find_input(inputs: &Json, value: &str, path: &str) -> Option<String> {
    match inputs {
        Json::Obj(pairs) => {
            for (k, v) in pairs {
                let sub = if path.is_empty() { k.clone() } else { format!("{}.{}", path, k) };
                if let Some(p) = find_input(v, value, &sub) {
                    return Some(p);
                }
            }
            None
        }
        Json::Arr(items) => {
            for (i, v) in items.iter().enumerate() {
                if let Some(p) = find_input(v, value, &format!("{}[{}]", path, i)) {
                    return Some(p);
                }
            }
            None
        }
        leaf => match leaf_text(leaf) {
            Some(t) if t == value && !value.is_empty() => Some(path.to_string()),
            _ => None,
        },
    }
}

fn lookup_path<'j>(inputs: &'j Json, path: &str) -> Option<&'j Json> {
    let mut cur = inputs;
    for part in path.split('.') {
        let (name, mut rest) = match part.find('[') {
            Some(i) => (&part[..i], &part[i..]),
            None => (part, ""),
        };
        if !name.is_empty() {
            cur = cur.get(name)?;
        }
        while let Some(end) = rest.find(']') {
            let idx: usize = rest[1..end].parse().ok()?;
            cur = cur.idx(idx)?;
            rest = &rest[end + 1..];
        }
    }
    Some(cur)
}

/// A literal, or `{"$input": "user.email"}` when the text came from an input.
fn bind_text(text: &str, inputs: &Json) -> Json {
    match find_input(inputs, text, "") {
        Some(path) => Json::obj(vec![("$input", Json::str(path))]),
        None => Json::str(text),
    }
}

fn resolve_text(j: &Json, inputs: &Json) -> Result<String, String> {
    if let Some(path) = j.get("$input").and_then(|p| p.as_str()) {
        return lookup_path(inputs, path).and_then(leaf_text).ok_or_else(|| format!("the inputs have no value at `{}`", path));
    }
    leaf_text(j).ok_or_else(|| "invalid value in trace".to_string())
}

/// One executed (or replayed) browser action.
struct Step {
    tool: String,
    /// Durable locators, best first (empty for goto/press/wait).
    targets: Vec<String>,
    /// text / value / url / key
    arg: Json,
    on: bool,
}

impl Step {
    fn to_json(&self) -> Json {
        let mut pairs = vec![("tool", Json::str(self.tool.clone()))];
        if let Some(first) = self.targets.first() {
            pairs.push(("target", Json::str(first.clone())));
            if self.targets.len() > 1 {
                pairs.push(("alts", Json::arr_of_strs(&self.targets[1..])));
            }
        }
        match self.tool.as_str() {
            "fill" => pairs.push(("text", self.arg.clone())),
            "select" => pairs.push(("value", self.arg.clone())),
            "check" => pairs.push(("on", Json::Bool(self.on))),
            "press" => pairs.push(("key", self.arg.clone())),
            "goto" => pairs.push(("url", self.arg.clone())),
            "wait" => pairs.push(("seconds", self.arg.clone())),
            _ => {}
        }
        Json::obj(pairs)
    }

    fn from_json(j: &Json) -> Option<Step> {
        let tool = j.get("tool")?.as_str()?.to_string();
        let mut targets = Vec::new();
        if let Some(t) = j.get("target").and_then(|t| t.as_str()) {
            targets.push(t.to_string());
        }
        if let Some(alts) = j.get("alts").and_then(|a| a.as_arr()) {
            targets.extend(alts.iter().filter_map(|a| a.as_str().map(|s| s.to_string())));
        }
        let arg = ["text", "value", "key", "url", "seconds"].iter().find_map(|k| j.get(k).cloned()).unwrap_or(Json::Null);
        Some(Step { tool, targets, arg, on: j.get("on").and_then(|b| b.as_bool()).unwrap_or(true) })
    }

    fn describe(&self, inputs: &Json) -> String {
        let target = self.targets.first().cloned().unwrap_or_default();
        let arg = resolve_text(&self.arg, inputs).unwrap_or_default();
        match self.tool.as_str() {
            "fill" => format!("fill {} with {}", target, quote(&arg)),
            "select" => format!("select {} in {}", quote(&arg), target),
            "check" => format!("{} {}", if self.on { "check" } else { "uncheck" }, target),
            "click" => format!("click {}", target),
            "press" => format!("press {}", arg),
            "goto" => format!("goto {}", arg),
            "wait" => format!("wait {}s", arg),
            other => other.to_string(),
        }
    }
}

/// Execute a step against the page. Locators are tried in order, waiting briefly for the page to catch up.
fn run_step(it: &Interp, page: &Value, step: &Step, inputs: &Json) -> Result<(), String> {
    let arg = match step.tool.as_str() {
        "click" | "check" => String::new(),
        _ => resolve_text(&step.arg, inputs)?,
    };
    let target = if step.targets.is_empty() {
        String::new()
    } else {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let found = it.with_page(page, |p| step.targets.iter().find(|t| p.exists(t)).cloned())?;
            if let Some(t) = found {
                break t;
            }
            if std::time::Instant::now() > deadline {
                return Err(format!("no element matches {}", step.targets.iter().map(|t| quote(t)).collect::<Vec<_>>().join(" or ")));
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    };
    it.with_page(page, |p| match step.tool.as_str() {
        "fill" => p.fill(&target, &arg),
        "select" => p.select(&target, &arg),
        "check" => p.check(&target, step.on),
        "click" => p.click(&target),
        "press" => p.press(&arg),
        "goto" => p.goto(&arg),
        "wait" => {
            std::thread::sleep(std::time::Duration::from_secs_f64(arg.parse::<f64>().unwrap_or(1.0).clamp(0.0, 30.0)));
            p.pump();
            Ok(())
        }
        other => Err(format!("unknown tool {:?}", other)),
    })?
}

/// Turn the model's reply into a step, mapping @refs to durable locators.
/// Models name things slightly differently: "action" for "tool", "selector" for "ref",
/// "value" for "text", `{"tool": "done"}` for `{"done": true}`. An unambiguous near-miss
/// is mapped onto the documented reply format instead of costing a model call — the same
/// policy as the compiler's mechanical fixes. Anything else is left for `parse_action`
/// to explain.
fn normalize_action(action: Json) -> Json {
    let Json::Obj(pairs) = action else { return action };
    let get = |keys: &[&str]| -> Option<Json> { keys.iter().find_map(|k| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())) };
    let tool_raw = get(&["tool", "action", "name", "type", "command"]).and_then(|t| t.as_str().map(|s| s.trim().to_lowercase()));
    let done_flag = get(&["done", "finished", "complete"]).and_then(|d| d.as_bool()) == Some(true);
    if done_flag || matches!(tool_raw.as_deref(), Some("done" | "finish" | "finished" | "complete" | "stop")) {
        let mut out = vec![("done".to_string(), Json::Bool(true))];
        if let Some(r) = get(&["result", "answer", "output"]) {
            out.push(("result".to_string(), r));
        }
        return Json::Obj(out);
    }
    let Some(tool_raw) = tool_raw else { return Json::Obj(pairs) };
    let (tool, forced_on): (&str, Option<bool>) = match tool_raw.as_str() {
        "fill" | "type" | "input" | "enter" | "enter_text" | "type_text" | "write" | "set" => ("fill", None),
        "select" | "choose" | "select_option" | "pick" => ("select", None),
        "check" | "tick" | "toggle" => ("check", None),
        "uncheck" | "untick" => ("check", Some(false)),
        "click" | "tap" | "press_button" | "submit" => ("click", None),
        "press" | "key" | "keypress" | "press_key" => ("press", None),
        "goto" | "navigate" | "open" | "go" | "visit" => ("goto", None),
        "wait" | "sleep" | "pause" => ("wait", None),
        _ => return Json::Obj(pairs),
    };
    let mut out = vec![("tool".to_string(), Json::str(tool))];
    if let Some(r) = get(&["ref", "element", "target", "id", "selector", "el"]) {
        out.push(("ref".to_string(), r));
    }
    let extra: Option<(&str, Option<Json>)> = match tool {
        "fill" => Some(("text", get(&["text", "value", "content", "input", "string"]))),
        "select" => Some(("value", get(&["value", "option", "text", "label", "choice"]))),
        "check" => Some(("on", forced_on.map(Json::Bool).or_else(|| get(&["on", "checked", "state", "value"])))),
        "press" => Some(("key", get(&["key", "keys", "value", "text"]))),
        "goto" => Some(("url", get(&["url", "href", "link", "value"]))),
        "wait" => Some(("seconds", get(&["seconds", "secs", "time", "duration"]))),
        _ => None,
    };
    if let Some((key, Some(v))) = extra {
        out.push((key.to_string(), v));
    }
    Json::Obj(out)
}

fn parse_action(action: &Json, snap: &Snapshot, inputs: &Json) -> Result<Step, String> {
    let tool = action.get("tool").and_then(|t| t.as_str()).ok_or_else(|| "the reply has no \"tool\" (or \"done\") field".to_string())?.to_string();
    let needs_ref = matches!(tool.as_str(), "fill" | "select" | "check" | "click");
    let mut targets = Vec::new();
    if needs_ref {
        let r = action.get("ref").and_then(|r| r.as_str()).ok_or_else(|| format!("`{}` needs a \"ref\" such as \"@e3\"", tool))?;
        let r = if r.starts_with('@') { r.to_string() } else { format!("@{}", r) };
        targets = snap.locators_of(&r);
        if targets.is_empty() {
            return Err(format!("{} is not an element of the current page; use a ref from the CURRENT PAGE listing", r));
        }
    }
    let text_arg = |key: &str| -> Result<Json, String> {
        let v = action.get(key).ok_or_else(|| format!("`{}` needs a \"{}\" field", tool, key))?;
        let t = leaf_text(v).ok_or_else(|| format!("\"{}\" must be a string", key))?;
        Ok(bind_text(&t, inputs))
    };
    let (arg, on) = match tool.as_str() {
        "fill" => (text_arg("text")?, true),
        "select" => (text_arg("value")?, true),
        "check" => (Json::Null, action.get("on").and_then(|b| b.as_bool()).unwrap_or(true)),
        "click" => (Json::Null, true),
        "press" => (Json::str(action.get("key").and_then(|k| k.as_str()).ok_or_else(|| "`press` needs a \"key\"".to_string())?), true),
        "goto" => (text_arg("url")?, true),
        "wait" => (Json::str(action.get("seconds").and_then(|s| s.as_f64()).unwrap_or(1.0).to_string()), true),
        other => return Err(format!("unknown tool {:?}; use fill, select, check, click, press, goto, wait or {{\"done\": true}}", other)),
    };
    Ok(Step { tool, targets, arg, on })
}

fn task_text(it: &Interp, goal: &GoalInfo, inputs: &Json, settings: &Settings) -> String {
    let mut out = format!("GOAL `{}`\n{}\n\nINPUTS\n", goal.name, goal.doc);
    match inputs {
        Json::Obj(pairs) if !pairs.is_empty() => {
            for (k, v) in pairs {
                out.push_str(&format!("{} = {}\n", k, v.dump()));
            }
        }
        _ => out.push_str("(none)\n"),
    }
    if goal.ret == Type::NoneT {
        out.push_str("\nWHEN DONE reply {\"done\": true}\n");
    } else {
        out.push_str(&format!("\nWHEN DONE reply {{\"done\": true, \"result\": R}} where R has this shape:\n{}\n", shape_of(&goal.ret, &it.prog)));
    }
    out.push_str("\nCHECKS the runtime measures at the end (`page` is the browser page, `result` your result):\n");
    for (i, c) in goal.checks.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", i + 1, c.src));
    }
    if !settings.context.is_empty() {
        out.push_str(&format!("\nCONTEXT\n{}\n", settings.context));
    }
    out
}

/// Replace result leaves with bindings so a replay can produce a fresh result:
/// values equal to an input become `$input`; text visible on the final page becomes `$text`.
fn bind_result(it: &Interp, page: &Value, result: &Json, inputs: &Json) -> Json {
    match result {
        Json::Obj(pairs) => Json::Obj(pairs.iter().map(|(k, v)| (k.clone(), bind_result(it, page, v, inputs))).collect()),
        Json::Arr(items) => Json::Arr(items.iter().map(|v| bind_result(it, page, v, inputs)).collect()),
        Json::Str(s) if !s.is_empty() => {
            if let Some(path) = find_input(inputs, s, "") {
                return Json::obj(vec![("$input", Json::str(path))]);
            }
            let js = format!(
                "(() => {{ const want = {}; const norm = (s) => (s || '').replace(/\\s+/g, ' ').trim(); \
                 const els = Array.from(document.querySelectorAll('body *')).filter((e) => norm(e.innerText) === want); \
                 if (!els.length) return null; els.sort((a, b) => (b.id ? 1 : 0) - (a.id ? 1 : 0) || a.querySelectorAll('*').length - b.querySelectorAll('*').length); \
                 return window.__iris ? window.__iris.locators(els[0])[0] : null; }})()",
                quote(s.trim())
            );
            let found = it.with_page(page, |p| p.eval(&js)).ok().and_then(|r| r.ok()).and_then(|j| j.as_str().map(|s| s.to_string()));
            match found {
                Some(locator) => Json::obj(vec![("$text", Json::str(locator))]),
                None => result.clone(),
            }
        }
        other => other.clone(),
    }
}

fn resolve_result(it: &Interp, page: &Value, bound: &Json, inputs: &Json) -> Result<Json, String> {
    match bound {
        Json::Obj(pairs) if pairs.len() == 1 && pairs[0].0 == "$input" => {
            let path = pairs[0].1.as_str().unwrap_or("");
            lookup_path(inputs, path).cloned().ok_or_else(|| format!("the inputs have no value at `{}`", path))
        }
        Json::Obj(pairs) if pairs.len() == 1 && pairs[0].0 == "$text" => {
            let locator = pairs[0].1.as_str().unwrap_or("").to_string();
            let text = it.with_page(page, |p| p.text(&locator))??;
            Ok(Json::Str(text))
        }
        Json::Obj(pairs) => {
            let mut out = Vec::new();
            for (k, v) in pairs {
                out.push((k.clone(), resolve_result(it, page, v, inputs)?));
            }
            Ok(Json::Obj(out))
        }
        Json::Arr(items) => {
            let mut out = Vec::new();
            for v in items {
                out.push(resolve_result(it, page, v, inputs)?);
            }
            Ok(Json::Arr(out))
        }
        other => Ok(other.clone()),
    }
}

fn err(it: &Interp, kind: &str, msg: String) -> Value {
    it.err(msg, kind)
}

pub fn solve_actions(it: &Interp, gid: usize, args: Vec<Value>) -> R<Value> {
    let goal = &it.prog.goals[gid];
    let env = it.rt.ext.goals();
    let mut frame = goal_frame(goal, &args);
    let settings = match eval_settings(it, goal, &mut frame, env) {
        Ok(s) => s,
        Err(m) => return Ok(err(it, "goal_config", m)),
    };
    let pc = page_class(it);
    let Some(page_idx) = goal.params.iter().position(|p| p.ty == Type::class(pc)) else {
        return Ok(err(it, "goal_config", format!("goal `{}` has no `Page` parameter to act on", goal.name)));
    };
    let page = args[page_idx].clone();
    let inputs = inputs_json(it, goal, &args);
    let rel = format!("{}.trace.json", goal.name);
    let spec = fnv64(&goal.src);

    if !settings.start.is_empty() {
        if let Err(m) = it.with_page(&page, |p| p.goto(&settings.start)).and_then(|r| r) {
            return Ok(err(it, "browser", format!("goal `{}`: cannot open the start page {}: {}", goal.name, settings.start, m)));
        }
    }

    let mut recorded: Vec<Step> = Vec::new();
    let mut history: Vec<String> = Vec::new();
    let mut feedback = String::new();
    let mut healing = false;

    // ---- 1. Replay the frozen trace: no model, same measurement. ----
    if env.mode != FrozenMode::Resolve {
        if let Some(doc) = env.project.read_frozen(&rel).and_then(|t| Json::parse(&t).ok()) {
            let steps: Vec<Step> = doc.get("steps").and_then(|s| s.as_arr()).map(|a| a.iter().filter_map(Step::from_json).collect()).unwrap_or_default();
            let total = steps.len();
            let mut failure: Option<String> = None;
            for (i, step) in steps.into_iter().enumerate() {
                let text = step.describe(&inputs);
                match run_step(it, &page, &step, &inputs) {
                    Ok(()) => {
                        history.push(format!("{}. {} -> ok (replayed)", i + 1, text));
                        recorded.push(step);
                    }
                    Err(m) => {
                        let mut why = format!("replay stopped at step {} of {} ({}): {}", i + 1, total, text, m);
                        if let Ok(Ok(snap)) = it.with_page(&page, |p| p.snapshot()) {
                            why.push_str(&format!("; the browser is at {}", snap.url));
                            for line in snap.text.lines().filter(|l| l.starts_with("ERROR SHOWN ON PAGE")) {
                                why.push_str(&format!("; {}", line));
                            }
                        }
                        failure = Some(why);
                        break;
                    }
                }
            }
            let mut board = Scoreboard::default();
            if failure.is_none() {
                let bound = doc.get("result").cloned().unwrap_or(Json::Null);
                match resolve_result(it, &page, &bound, &inputs).and_then(|j| decode(&j, &goal.ret, &it.prog, "result")) {
                    Ok(v) => {
                        frame[goal.result_slot as usize] = v.clone();
                        board = eval_checks(it, goal, &mut frame);
                        if board.met() {
                            env.say(format!("[goal {}] replayed {} frozen step(s): {} — no model call", goal.name, total, board.summary()));
                            return Ok(Value::ok(v));
                        }
                        failure = Some(format!("the replayed steps no longer satisfy the checks:\n{}", board.render()));
                    }
                    Err(m) => failure = Some(format!("the replayed result could not be produced: {}", m)),
                }
            }
            let why = failure.unwrap_or_default();
            env.say(format!("[goal {}] {}", goal.name, why));
            if env.mode == FrozenMode::Frozen || !settings.heal {
                return Ok(err(it, "goal_unmet", format!("goal `{}`: {}", goal.name, why.lines().next().unwrap_or(""))));
            }
            env.say(format!("[goal {}] healing: handing the page to the model from here", goal.name));
            healing = true;
            feedback = if board.checks.is_empty() { format!("A recorded action sequence was replayed but {}. Continue from the current page.", why) } else { format!("A recorded action sequence was replayed, but the outcome is wrong.\n{}Correct what is off, then finish.", board.feedback()) };
        }
    }
    if env.mode == FrozenMode::Frozen {
        return Ok(err(it, "goal_unfrozen", format!("goal `{}` has no frozen trace (expected frozen/{}), and --frozen forbids calling a model", goal.name, rel)));
    }

    // ---- 2. Live: observe, ask for one action, execute, measure. ----
    let (provider, model) = match llm::resolve(settings.provider.as_deref(), &settings.model) {
        Ok(x) => x,
        Err(m) => return Ok(err(it, "goal_provider", format!("goal `{}`: {}", goal.name, m))),
    };
    let task = task_text(it, goal, &inputs, &settings);
    let mut done_attempts = 0usize;
    let mut spent: i64 = 0;
    let mut last_board = Scoreboard::default();
    let mut used_model;
    for step_no in 1..=settings.steps {
        let snap = match it.with_page(&page, |p| p.snapshot()).and_then(|r| r) {
            Ok(s) => s,
            Err(m) => return Ok(err(it, "browser", format!("goal `{}`: cannot read the page: {}", goal.name, m))),
        };
        let mut prompt = task.clone();
        prompt.push_str("\nACTIONS SO FAR\n");
        if history.is_empty() {
            prompt.push_str("(none yet)\n");
        }
        // Keep the prompt bounded: the most recent actions matter most.
        let skip = history.len().saturating_sub(40);
        if skip > 0 {
            prompt.push_str(&format!("({} earlier actions omitted)\n", skip));
        }
        for h in history.iter().skip(skip) {
            prompt.push_str(h);
            prompt.push('\n');
        }
        if !feedback.is_empty() {
            prompt.push_str(&format!("\nFEEDBACK FROM THE RUNTIME\n{}\n", feedback));
        }
        prompt.push_str(&format!("\nCURRENT PAGE\n{}\nReply with the next action as one JSON object.", snap.text));
        let req = LlmRequest {
            system: AGENT_SYSTEM.to_string(),
            messages: vec![ChatMessage { role: "user", content: prompt }],
            model: model.clone(),
            max_tokens: settings.max_tokens.min(4000),
            temperature: settings.temperature,
            effort: settings.effort.clone(),
            timeout_ms: (settings.timeout * 1000.0) as u64,
            schema: None,
        };
        let resp = match llm::complete(&provider, &req, &env.state) {
            Ok(r) => r,
            Err(m) => return Ok(err(it, "goal_provider", format!("goal `{}`: model call failed: {}", goal.name, m))),
        };
        used_model = resp.model.clone();
        spent += resp.input_tokens + resp.output_tokens;
        feedback.clear();
        let Some(action) = extract_json_lenient(&llm::strip_reasoning(&resp.text)) else {
            feedback = "Your reply was not a JSON object. Reply with exactly one JSON action.".to_string();
            history.push(format!("{}. (unparseable reply) -> rejected", history.len() + 1));
            continue;
        };
        let action = normalize_action(action);
        if action.get("done").and_then(|d| d.as_bool()) == Some(true) {
            let result_json = action.get("result").cloned().unwrap_or(Json::Null);
            let board = match decode(&result_json, &goal.ret, &it.prog, "result") {
                Ok(v) => {
                    frame[goal.result_slot as usize] = v;
                    eval_checks(it, goal, &mut frame)
                }
                Err(m) => Scoreboard::broken(format!("the result has the wrong shape: {}", m), goal.checks.len()),
            };
            done_attempts += 1;
            env.log_attempt(&goal.name, "actions", done_attempts, &req, &resp.text, &board);
            env.say(format!("[goal {}] step {}: model says done — measured {}", goal.name, step_no, board.summary()));
            if board.met() {
                let value = frame[goal.result_slot as usize].clone();
                freeze_trace(it, goal, &page, &rel, &spec, &recorded, &result_json, &inputs, &used_model, &provider.describe(), healing, &settings);
                return Ok(Value::ok(value));
            }
            for line in board.failed_lines() {
                env.say(format!("    ✗ {}", line.replace('\n', "\n      ")));
            }
            feedback = format!("You said done, but the goal is not met.\n{}Keep working: correct what is off (go back if you must), then say done again.", board.feedback());
            history.push(format!("{}. done -> rejected: {} of {} checks pass", history.len() + 1, board.passed(), board.total()));
            last_board = board;
            if done_attempts >= settings.attempts {
                break;
            }
            continue;
        }
        match parse_action(&action, &snap, &inputs) {
            Ok(step) => {
                let reference = action.get("ref").and_then(|r| r.as_str()).unwrap_or("");
                let shown = match step.tool.as_str() {
                    "fill" => format!("fill {} with {}", reference, quote(&resolve_text(&step.arg, &inputs).unwrap_or_default())),
                    "select" => format!("select {} in {}", quote(&resolve_text(&step.arg, &inputs).unwrap_or_default()), reference),
                    "check" => format!("{} {}", if step.on { "check" } else { "uncheck" }, reference),
                    "click" => format!("click {}", reference),
                    _ => step.describe(&inputs),
                };
                let label = snap.elements.iter().find(|e| e.reference == reference).map(|e| format!(" [{}]", e.line)).unwrap_or_default();
                match run_step(it, &page, &step, &inputs) {
                    Ok(()) => {
                        env.say(format!("[goal {}] step {}: {} -> ok", goal.name, step_no, shown));
                        history.push(format!("{}. {}{} -> ok", history.len() + 1, shown, label));
                        recorded.push(step);
                        // Goals without a result are complete the moment every check holds.
                        if goal.ret == Type::NoneT {
                            frame[goal.result_slot as usize] = Value::None;
                            let board = eval_checks(it, goal, &mut frame);
                            if board.met() {
                                env.say(format!("[goal {}] all checks hold after step {}", goal.name, step_no));
                                freeze_trace(it, goal, &page, &rel, &spec, &recorded, &Json::Null, &inputs, &used_model, &provider.describe(), healing, &settings);
                                return Ok(Value::ok(Value::None));
                            }
                            last_board = board;
                        }
                    }
                    Err(m) => {
                        env.say(format!("[goal {}] step {}: {} -> failed: {}", goal.name, step_no, shown, m));
                        history.push(format!("{}. {}{} -> FAILED: {}", history.len() + 1, shown, label, m));
                        feedback = format!("The last action failed: {}", m);
                    }
                }
            }
            Err(m) => {
                history.push(format!("{}. {} -> rejected: {}", history.len() + 1, action.dump(), m));
                feedback = format!("Your last reply was rejected: {}", m);
            }
        }
        if settings.budget > 0 && spent >= settings.budget {
            env.say(format!("[goal {}] token budget of {} exhausted", goal.name, settings.budget));
            break;
        }
    }
    if last_board.checks.is_empty() {
        frame[goal.result_slot as usize] = Value::None;
        last_board = eval_checks(it, goal, &mut frame);
    }
    Ok(err(
        it,
        "goal_unmet",
        format!("goal `{}` was not met within {} step(s); last measurement {}: {}", goal.name, settings.steps, last_board.summary(), last_board.failed_lines().join(" | ")),
    ))
}

#[allow(clippy::too_many_arguments)]
fn freeze_trace(it: &Interp, goal: &GoalInfo, page: &Value, rel: &str, spec: &str, recorded: &[Step], result: &Json, inputs: &Json, model: &str, provider: &str, healed: bool, settings: &Settings) {
    let env = it.rt.ext.goals();
    if !settings.freeze {
        return;
    }
    let bound = bind_result(it, page, result, inputs);
    let literals = recorded.iter().filter(|s| matches!(s.tool.as_str(), "fill" | "select") && s.arg.get("$input").is_none()).count();
    let doc = Json::obj(vec![
        ("goal", Json::str(goal.name.clone())),
        ("spec", Json::str(spec)),
        ("model", Json::str(model)),
        ("provider", Json::str(provider)),
        ("solved_at", Json::str(utc_timestamp())),
        ("healed", Json::Bool(healed)),
        ("recorded_with_inputs", inputs.clone()),
        ("steps", Json::Arr(recorded.iter().map(|s| s.to_json()).collect())),
        ("result", bound),
    ]);
    match env.project.write_frozen(rel, &doc.pretty()) {
        Ok(path) => {
            env.say(format!("[goal {}] met — {} step(s) frozen to {}", goal.name, recorded.len(), path));
            if literals > 0 {
                env.say(format!("[goal {}] note: {} typed value(s) did not come verbatim from the inputs and are stored as literals; replays with other inputs are still measured by the checks", goal.name, literals));
            }
        }
        Err(m) => env.say(format!("[goal {}] met (trace not frozen: {})", goal.name, m)),
    }
    let _ = goal::fnv64;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(text: &str) -> String {
        normalize_action(Json::parse(text).unwrap()).dump()
    }

    /// Near-misses of the action format are mapped onto it; the documented format passes through.
    #[test]
    fn action_near_misses() {
        let fill = Json::parse(r#"{"tool": "fill", "ref": "@e3", "text": "ada@example.com"}"#).unwrap().dump();
        assert_eq!(norm(r#"{"tool": "fill", "ref": "@e3", "text": "ada@example.com"}"#), fill);
        assert_eq!(norm(r#"{"action": "type", "element": "@e3", "value": "ada@example.com"}"#), fill);
        assert_eq!(norm(r#"{"type": "input", "target": "@e3", "content": "ada@example.com", "why": "the email field"}"#), fill);
        let select = Json::parse(r#"{"tool": "select", "ref": "@e7", "value": "pro"}"#).unwrap().dump();
        assert_eq!(norm(r#"{"action": "choose", "selector": "@e7", "option": "pro"}"#), select);
        let off = Json::parse(r#"{"tool": "check", "ref": "@e9", "on": false}"#).unwrap().dump();
        assert_eq!(norm(r#"{"tool": "uncheck", "ref": "@e9"}"#), off);
        assert_eq!(norm(r#"{"tool": "check", "ref": "@e9", "checked": false}"#), off);
        let click = Json::parse(r#"{"tool": "click", "ref": "@e2"}"#).unwrap().dump();
        assert_eq!(norm(r#"{"action": "submit", "id": "@e2"}"#), click);
        let done = Json::parse(r#"{"done": true, "result": {"confirmation": "IR-1"}}"#).unwrap().dump();
        assert_eq!(norm(r#"{"tool": "done", "result": {"confirmation": "IR-1"}}"#), done);
        assert_eq!(norm(r#"{"action": "finish", "answer": {"confirmation": "IR-1"}}"#), done);
        assert_eq!(norm(r#"{"done": true, "result": {"confirmation": "IR-1"}}"#), done);
        // An unknown tool is not guessed at: the model is told what exists.
        assert_eq!(norm(r#"{"tool": "hover", "ref": "@e1"}"#), Json::parse(r#"{"tool": "hover", "ref": "@e1"}"#).unwrap().dump());
    }
}
