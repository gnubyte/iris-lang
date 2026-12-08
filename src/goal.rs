//! The goal engine: measured, replayable LLM work.
//!
//! A `goal` declares *what must be true* (`check` lines). The engine asks a
//! model for an answer, measures every check in absolute terms (pass/fail,
//! the actual values, and a numeric distance), feeds the exact misses back,
//! and repeats until all checks hold or the attempt budget runs out. The
//! accepted answer is frozen on disk; later runs replay it — re-measuring
//! the checks — without calling a model.

use crate::ast::CmpOp;
use crate::convert::{decode, schema_of, shape_of, to_json};
use crate::diag::{levenshtein, Span};
use crate::driver::Project;
use crate::interp::{Interp, Unwind, R};
use crate::ir::*;
use crate::json::{extract_json_lenient, Json};
use crate::llm::{self, ChatMessage, LlmRequest, ProviderState};
use crate::types::Type;
use crate::value::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrozenMode {
    /// Replay frozen artifacts when they still pass; otherwise ask a model.
    Auto,
    /// Never call a model. Missing or failing artifacts are errors.
    Frozen,
    /// Ignore frozen artifacts and solve again.
    Resolve,
}

/// Process-wide configuration and bookkeeping for goals.
pub struct GoalEnv {
    pub project: Project,
    pub mode: FrozenMode,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub state: ProviderState,
    pub quiet: bool,
    pub run_id: String,
    /// One entry per code goal solved in this process (feeds the `iris solve` report).
    pub stats: std::sync::Mutex<Vec<SolveStat>>,
}

/// How hard a model had to work to implement one code goal.
#[derive(Clone, Debug)]
pub struct SolveStat {
    pub goal: String,
    pub met: bool,
    pub attempts: usize,
    /// Did the very first reply compile (after automatic fixes)?
    pub first_compiled: bool,
    /// Mechanical fixes the compiler applied to the model's code across all attempts.
    pub autofixes: usize,
}

impl GoalEnv {
    pub fn new(project: Project, mode: FrozenMode, provider: Option<String>, model: Option<String>) -> GoalEnv {
        let provider = provider.or_else(|| std::env::var("IRIS_PROVIDER").ok().filter(|s| !s.is_empty()));
        GoalEnv { project, mode, provider, model, state: ProviderState::default(), quiet: std::env::var("IRIS_QUIET").is_ok(), run_id: run_stamp(), stats: std::sync::Mutex::new(Vec::new()) }
    }

    pub fn say(&self, text: impl AsRef<str>) {
        if !self.quiet {
            eprintln!("{}", text.as_ref());
        }
    }

    /// Append one attempt to the run log (`.iris/runs/...`). Logs feed `iris corpus`.
    pub fn log_attempt(&self, goal: &str, mode: &str, attempt: usize, req: &LlmRequest, response: &str, board: &Scoreboard) {
        if self.project.bundle.is_some() {
            return;
        }
        let dir = format!("{}/.iris/runs/{}", self.project.root, self.run_id);
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let mut md = format!("# goal `{}` — attempt {}\n\nmodel: {}\n\n## system\n\n{}\n", goal, attempt, req.model, req.system);
        for m in &req.messages {
            md.push_str(&format!("\n## {}\n\n{}\n", m.role, m.content));
        }
        md.push_str(&format!("\n## response\n\n{}\n\n## scoreboard\n\n{}\n", response, board.render()));
        let _ = std::fs::write(format!("{}/{}-attempt-{}.md", dir, goal, attempt), md);
        let line = Json::obj(vec![
            ("ts", Json::str(utc_timestamp())),
            ("goal", Json::str(goal)),
            ("mode", Json::str(mode)),
            ("attempt", Json::Int(attempt as i64)),
            ("model", Json::str(req.model.clone())),
            ("system", Json::str(req.system.clone())),
            ("messages", Json::Arr(req.messages.iter().map(|m| Json::obj(vec![("role", Json::str(m.role)), ("content", Json::str(m.content.clone()))])).collect())),
            ("response", Json::str(response)),
            ("passed", Json::Int(board.passed() as i64)),
            ("total", Json::Int(board.total() as i64)),
            ("met", Json::Bool(board.met())),
        ]);
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{}/.iris/runs/attempts.jsonl", self.project.root)) {
            let _ = writeln!(f, "{}", line.dump());
        }
    }
}

// ------------------------------------------------------------- utilities

/// FNV-1a 64-bit, as 16 hex digits. Used for artifact keys (stable across runs and platforms).
pub fn fnv64(text: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", h)
}

/// `2026-11-21T21:04:05Z`
pub fn utc_timestamp() -> String {
    let secs = crate::clock::unix_secs() as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    // Civil date from days since epoch (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60)
}

fn run_stamp() -> String {
    utc_timestamp().replace([':', '-'], "").replace('T', "-").trim_end_matches('Z').to_string()
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

// ------------------------------------------------------------ scoreboard

#[derive(Clone, Debug)]
pub struct CheckResult {
    pub src: String,
    pub msg: String,
    pub pass: bool,
    /// The measured values and what was wrong, in words.
    pub detail: String,
    /// 0 when the check passes; otherwise how far off it is.
    pub distance: f64,
}

/// The measured state of one attempt.
#[derive(Clone, Debug, Default)]
pub struct Scoreboard {
    pub checks: Vec<CheckResult>,
    /// Set when the reply could not even be measured (not JSON, wrong type, does not compile).
    pub broken: String,
    pub total_checks: usize,
}

impl Scoreboard {
    pub fn broken(msg: impl Into<String>, total: usize) -> Scoreboard {
        Scoreboard { checks: Vec::new(), broken: msg.into(), total_checks: total }
    }
    pub fn passed(&self) -> usize {
        self.checks.iter().filter(|c| c.pass).count()
    }
    pub fn total(&self) -> usize {
        self.total_checks.max(self.checks.len())
    }
    pub fn met(&self) -> bool {
        self.broken.is_empty() && self.checks.iter().all(|c| c.pass)
    }
    pub fn distance(&self) -> f64 {
        self.checks.iter().map(|c| c.distance).sum()
    }
    /// 0.0 ..= 1.0; exactly 1.0 only when met. Failed checks earn partial credit by closeness.
    pub fn progress(&self) -> f64 {
        if self.met() {
            return 1.0;
        }
        if !self.broken.is_empty() || self.total() == 0 {
            return 0.0;
        }
        let credit: f64 = self.checks.iter().map(|c| if c.pass { 1.0 } else { 0.5 / (1.0 + c.distance) }).sum();
        (credit / self.total() as f64).min(0.999)
    }
    pub fn better_than(&self, other: &Scoreboard) -> bool {
        self.progress() > other.progress()
    }
    pub fn summary(&self) -> String {
        if !self.broken.is_empty() {
            return format!("unusable reply ({})", clip(&self.broken, 100));
        }
        if self.met() {
            return format!("all {} checks pass", self.total());
        }
        format!("{}/{} checks pass (closeness {:.0}%)", self.passed(), self.total(), self.progress() * 100.0)
    }
    pub fn failed_lines(&self) -> Vec<String> {
        self.checks
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.pass)
            .map(|(i, c)| {
                let label = if c.msg.is_empty() { String::new() } else { format!(" — {}", c.msg) };
                format!("check {}: `{}`{}\n    {}", i + 1, c.src, label, c.detail)
            })
            .collect()
    }
    /// Multi-line report for humans.
    pub fn render(&self) -> String {
        if !self.broken.is_empty() {
            return format!("unusable reply: {}", self.broken);
        }
        let mut out = String::new();
        for (i, c) in self.checks.iter().enumerate() {
            let mark = if c.pass { "pass" } else { "FAIL" };
            out.push_str(&format!("  [{}] {}. {}", mark, i + 1, c.src));
            if !c.msg.is_empty() {
                out.push_str(&format!("  — {}", c.msg));
            }
            out.push('\n');
            if !c.pass {
                out.push_str(&format!("         {}\n", c.detail));
            }
        }
        out.push_str(&format!("  => {}", self.summary()));
        out
    }
    /// What the model is told after a miss.
    pub fn feedback(&self) -> String {
        if !self.broken.is_empty() {
            return format!("Your reply could not be used:\n{}", self.broken);
        }
        let passed: Vec<String> = self.checks.iter().enumerate().filter(|(_, c)| c.pass).map(|(i, _)| (i + 1).to_string()).collect();
        let mut out = format!("Not met yet: {} of {} checks pass.\nFAILED:\n", self.passed(), self.total());
        for line in self.failed_lines() {
            out.push_str(&format!("- {}\n", line));
        }
        if !passed.is_empty() {
            out.push_str(&format!("PASSED: checks {}\n", passed.join(", ")));
        }
        out
    }
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("met", Json::Bool(self.met())),
            ("passed", Json::Int(self.passed() as i64)),
            ("total", Json::Int(self.total() as i64)),
            ("progress", Json::Float(self.progress())),
            ("broken", Json::str(self.broken.clone())),
            (
                "checks",
                Json::Arr(
                    self.checks
                        .iter()
                        .map(|c| {
                            Json::obj(vec![
                                ("check", Json::str(c.src.clone())),
                                ("message", Json::str(c.msg.clone())),
                                ("pass", Json::Bool(c.pass)),
                                ("detail", Json::str(c.detail.clone())),
                                ("distance", Json::Float(c.distance)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }
}

/// Explain why `l == r` is false and by how much.
fn diff_values(it: &Interp, got: &Value, want: &Value) -> (f64, String) {
    let r = |v: &Value| clip(&it.repr(v), 120);
    match (got, want) {
        (Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
            let d = (got.as_float() - want.as_float()).abs();
            (d, format!("off by {}", crate::value::fmt_float(d).trim_end_matches(".0")))
        }
        (Value::Str(a), Value::Str(b)) => {
            let d = if a.len() <= 4000 && b.len() <= 4000 { levenshtein(a, b) as f64 } else { (a.len() as f64 - b.len() as f64).abs() + 1.0 };
            let pos = a.chars().zip(b.chars()).position(|(x, y)| x != y).unwrap_or(a.chars().count().min(b.chars().count()));
            (d.max(1.0), format!("{} character edit(s) apart; first difference at position {}", d as i64, pos))
        }
        (Value::Dict(a), Value::Dict(b)) => {
            let mut lines = Vec::new();
            let mut n = 0usize;
            for (k, v) in b.iter() {
                match a.get(k) {
                    None => {
                        n += 1;
                        lines.push(format!("{} is missing (expected {})", r(k), r(v)));
                    }
                    Some(x) if x != v => {
                        n += 1;
                        lines.push(format!("{}: got {}, expected {}", r(k), r(x), r(v)));
                    }
                    _ => {}
                }
            }
            for (k, v) in a.iter() {
                if !b.contains(k) {
                    n += 1;
                    lines.push(format!("{} is unexpected (got {})", r(k), r(v)));
                }
            }
            let shown: Vec<String> = lines.iter().take(12).cloned().collect();
            let more = if lines.len() > 12 { format!("; and {} more", lines.len() - 12) } else { String::new() };
            (n.max(1) as f64, format!("{} entr{} differ: {}{}", n, if n == 1 { "y" } else { "ies" }, shown.join("; "), more))
        }
        (Value::List(a), Value::List(b)) | (Value::Tuple(a), Value::Tuple(b)) => {
            let mut lines = Vec::new();
            let mut n = (a.len() as i64 - b.len() as i64).unsigned_abs() as usize;
            if a.len() != b.len() {
                lines.push(format!("length {} instead of {}", a.len(), b.len()));
            }
            for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
                if x != y {
                    n += 1;
                    if lines.len() < 8 {
                        lines.push(format!("item {}: got {}, expected {}", i, r(x), r(y)));
                    }
                }
            }
            (n.max(1) as f64, lines.join("; "))
        }
        (Value::Set(a), Value::Set(b)) => {
            let missing: Vec<String> = b.keys().filter(|k| !a.contains(k)).map(|k| r(k)).collect();
            let extra: Vec<String> = a.keys().filter(|k| !b.contains(k)).map(|k| r(k)).collect();
            let n = missing.len() + extra.len();
            (n.max(1) as f64, format!("missing: [{}]; unexpected: [{}]", clip(&missing.join(", "), 200), clip(&extra.join(", "), 200)))
        }
        (Value::Obj(a), Value::Obj(b)) if a.class == b.class => {
            let info = &it.prog.meta.classes[a.class as usize];
            let mut lines = Vec::new();
            for (i, (x, y)) in a.fields.iter().zip(b.fields.iter()).enumerate() {
                if x != y {
                    let name = info.fields.get(i).map(|f| f.name.as_str()).unwrap_or("?");
                    lines.push(format!("{}: got {}, expected {}", name, r(x), r(y)));
                }
            }
            (lines.len().max(1) as f64, format!("{} field(s) differ: {}", lines.len(), lines.join("; ")))
        }
        _ => (1.0, String::new()),
    }
}

fn measure_cmp(it: &Interp, op: CmpOp, l: &Value, r: &Value, lhs_src: &str, rhs_src: &str, rhs_const: bool, lhs_const: bool) -> (bool, String, f64) {
    let pass = crate::interp::compare_vals(op, l, r);
    if pass {
        return (true, String::new(), 0.0);
    }
    let mut detail = String::new();
    if !lhs_const {
        detail.push_str(&format!("{} = {}", lhs_src, clip(&it.repr(l), 300)));
    }
    if !rhs_const {
        if !detail.is_empty() {
            detail.push_str(", ");
        }
        detail.push_str(&format!("{} = {}", rhs_src, clip(&it.repr(r), 300)));
    }
    // The measured value is normally on the left (`check result.x == 3`); swap when written the other way round.
    let measured_left = !(rhs_src.contains("result") || rhs_src.contains("page")) || lhs_src.contains("result") || lhs_src.contains("page");
    let (got, want) = if measured_left { (l, r) } else { (r, l) };
    let (distance, extra) = match op {
        CmpOp::Eq | CmpOp::Is => diff_values(it, got, want),
        CmpOp::Ne | CmpOp::IsNot => (1.0, "the two sides are equal but must differ".to_string()),
        _ => match (l, r) {
            (Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
                let d = (l.as_float() - r.as_float()).abs().max(1e-9);
                (d, format!("must be {} {}; off by {}", op.symbol(), clip(&it.repr(r), 60), crate::value::fmt_float(d).trim_end_matches(".0")))
            }
            _ => (1.0, format!("must be {} the right-hand side", op.symbol())),
        },
    };
    if !extra.is_empty() {
        if !detail.is_empty() {
            detail.push_str("; ");
        }
        detail.push_str(&extra);
    }
    (false, detail, distance)
}

fn eval_guarded(it: &Interp, e: &CExpr, frame: &mut Vec<Value>) -> Result<Value, String> {
    match it.eval(e, frame) {
        Ok(v) => Ok(v),
        Err(Unwind::Trap(t)) => Err(t.msg.clone()),
        Err(Unwind::Return(v)) => Ok(v),
        Err(Unwind::Exit(_)) => Err("exit() was called".to_string()),
    }
}

fn measure(it: &Interp, plan: &CheckPlan, frame: &mut Vec<Value>) -> (bool, String, f64) {
    let failed = |msg: String| (false, format!("could not be evaluated: {}", msg), 1.0e6);
    match plan {
        CheckPlan::Cmp { op, lhs, rhs, lhs_src, rhs_src } => {
            let l = match eval_guarded(it, lhs, frame) {
                Ok(v) => v,
                Err(m) => return failed(m),
            };
            let r = match eval_guarded(it, rhs, frame) {
                Ok(v) => v,
                Err(m) => return failed(m),
            };
            measure_cmp(it, *op, &l, &r, lhs_src, rhs_src, matches!(rhs, CExpr::Const(_)), matches!(lhs, CExpr::Const(_)))
        }
        CheckPlan::In { item, container, negated, item_src, container_src } => {
            let i = match eval_guarded(it, item, frame) {
                Ok(v) => v,
                Err(m) => return failed(m),
            };
            let c = match eval_guarded(it, container, frame) {
                Ok(v) => v,
                Err(m) => return failed(m),
            };
            let found = crate::interp::contains(&c, &i);
            if found != *negated {
                (true, String::new(), 0.0)
            } else {
                let verb = if *negated { "must not be in" } else { "is not in" };
                let left = if matches!(item, CExpr::Const(_)) { item_src.clone() } else { format!("{} = {}", item_src, clip(&it.repr(&i), 200)) };
                let right = if matches!(container, CExpr::Const(_)) { container_src.clone() } else { format!("{} (= {})", container_src, clip(&it.repr(&c), 300)) };
                (false, format!("{} {} {}", left, verb, right), 1.0)
            }
        }
        CheckPlan::All(parts) => {
            let mut pass = true;
            let mut details = Vec::new();
            let mut distance = 0.0;
            for p in parts {
                let (ok, d, dist) = measure(it, p, frame);
                if !ok {
                    pass = false;
                    details.push(d);
                    distance += dist;
                }
            }
            (pass, details.join(" AND "), distance)
        }
        CheckPlan::ForAll { clauses, inner, binds } => {
            let mut total = 0usize;
            let mut fails = 0usize;
            let mut distance = 0.0;
            let mut first = String::new();
            let mut error: Option<String> = None;
            for_each_binding(it, clauses, 0, frame, &mut error, &mut |it, frame| {
                total += 1;
                let (ok, detail, dist) = measure(it, inner, frame);
                if !ok {
                    fails += 1;
                    distance += dist.min(1.0e6);
                    if first.is_empty() {
                        let vars: Vec<String> = binds
                            .iter()
                            .map(|(name, root)| {
                                let v = match root {
                                    Root::Local(s) => frame[*s as usize].clone(),
                                    Root::Global(_) => Value::None,
                                };
                                format!("{} = {}", name, clip(&it.repr(&v), 80))
                            })
                            .collect();
                        first = format!("for {}: {}", vars.join(", "), detail);
                    }
                }
            });
            if let Some(m) = error {
                return failed(m);
            }
            if fails == 0 {
                (true, String::new(), 0.0)
            } else {
                (false, format!("{} of {} item(s) fail; first failure {}", fails, total, first), distance)
            }
        }
        CheckPlan::Bool(e) => match eval_guarded(it, e, frame) {
            Ok(v) if v.as_bool() => (true, String::new(), 0.0),
            Ok(_) => (false, "the condition is false".to_string(), 1.0),
            Err(m) => failed(m),
        },
    }
}

/// Enumerate the bindings of comprehension clauses, calling `body` for each.
fn for_each_binding(it: &Interp, clauses: &[CClause], ci: usize, frame: &mut Vec<Value>, error: &mut Option<String>, body: &mut dyn FnMut(&Interp, &mut Vec<Value>)) {
    if error.is_some() {
        return;
    }
    if ci == clauses.len() {
        body(it, frame);
        return;
    }
    let clause = &clauses[ci];
    let items = match eval_guarded(it, &clause.iter, frame) {
        Ok(v) => it.iter_items(&v),
        Err(m) => {
            *error = Some(m);
            return;
        }
    };
    'items: for item in items.iter() {
        if !it.match_pat(&clause.pat, item, frame) {
            continue;
        }
        for cond in &clause.conds {
            match eval_guarded(it, cond, frame) {
                Ok(v) if v.as_bool() => {}
                Ok(_) => continue 'items,
                Err(m) => {
                    *error = Some(m);
                    return;
                }
            }
        }
        for_each_binding(it, clauses, ci + 1, frame, error, body);
    }
}

/// Measure every check of a goal against the given frame.
pub fn eval_checks(it: &Interp, goal: &GoalInfo, frame: &mut Vec<Value>) -> Scoreboard {
    let mut board = Scoreboard { checks: Vec::new(), broken: String::new(), total_checks: goal.checks.len() };
    for c in &goal.checks {
        let (pass, detail, distance) = measure(it, &c.plan, frame);
        let msg = match &c.msg {
            Some(m) => eval_guarded(it, m, frame).map(|v| it.show(&v)).unwrap_or_default(),
            None => String::new(),
        };
        board.checks.push(CheckResult { src: c.src.clone(), msg, pass, detail, distance });
    }
    board
}

pub fn goal_frame(goal: &GoalInfo, args: &[Value]) -> Vec<Value> {
    let mut frame = vec![Value::None; goal.nslots.max(args.len() as u32 + 1) as usize];
    for (i, a) in args.iter().enumerate() {
        frame[i] = a.clone();
    }
    frame
}

// -------------------------------------------------------------- settings

#[derive(Clone, Debug)]
pub struct Settings {
    pub model: String,
    pub provider: Option<String>,
    pub attempts: usize,
    pub steps: usize,
    pub budget: i64,
    pub max_tokens: i64,
    pub timeout: f64,
    pub temperature: Option<f64>,
    pub effort: Option<String>,
    pub start: String,
    pub context: String,
    pub freeze: bool,
    pub heal: bool,
}

pub fn eval_settings(it: &Interp, goal: &GoalInfo, frame: &mut Vec<Value>, env: &GoalEnv) -> Result<Settings, String> {
    let mut s = Settings {
        model: String::new(),
        provider: None,
        attempts: if goal.mode == GoalMode::Code { 6 } else { 5 },
        steps: 40,
        budget: 0,
        max_tokens: 16000,
        timeout: 120.0,
        temperature: None,
        effort: None,
        start: String::new(),
        context: String::new(),
        freeze: true,
        heal: true,
    };
    for (key, e) in &goal.settings {
        let v = eval_guarded(it, e, frame).map_err(|m| format!("goal setting `{}`: {}", key, m))?;
        match key.as_str() {
            "model" => s.model = v.as_str().to_string(),
            "provider" => s.provider = Some(v.as_str().to_string()),
            "attempts" => s.attempts = v.as_int().max(1) as usize,
            "steps" => s.steps = v.as_int().max(1) as usize,
            "budget" => s.budget = v.as_int(),
            "max_tokens" => s.max_tokens = v.as_int().max(16),
            "timeout" => s.timeout = v.as_float().max(1.0),
            "temperature" => s.temperature = Some(v.as_float()),
            "effort" => s.effort = Some(v.as_str().to_string()),
            "start" => s.start = v.as_str().to_string(),
            "context" => s.context = v.as_str().to_string(),
            "freeze" => s.freeze = v.as_bool(),
            "heal" => s.heal = v.as_bool(),
            _ => {}
        }
    }
    // Command-line / environment overrides win (used for testing with scripted providers).
    if let Some(m) = &env.model {
        s.model = m.clone();
    }
    if env.provider.is_some() {
        s.provider = env.provider.clone();
    }
    Ok(s)
}

// ------------------------------------------------------------ value mode

fn inputs_json(it: &Interp, goal: &GoalInfo, args: &[Value]) -> Json {
    Json::Obj(goal.params.iter().zip(args.iter()).map(|(p, a)| (p.name.clone(), to_json(a, &it.prog))).collect())
}

fn checks_text(goal: &GoalInfo) -> String {
    let mut out = String::new();
    for (i, c) in goal.checks.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", i + 1, c.src));
    }
    out
}

const VALUE_SYSTEM: &str = "You are the solver for a goal declared in an Iris program.\n\
Reply with exactly one JSON value and nothing else: no prose, no code fences.\n\
Your reply is parsed, type-checked and then measured by the Iris runtime against the listed checks. \
If a check fails you are told exactly which one and by how much, and asked again.";

fn value_task(it: &Interp, goal: &GoalInfo, args: &[Value], settings: &Settings) -> String {
    let mut out = format!("GOAL `{}`\n{}\n\nINPUTS\n", goal.name, goal.doc);
    if goal.params.is_empty() {
        out.push_str("(none)\n");
    }
    for (p, a) in goal.params.iter().zip(args.iter()) {
        out.push_str(&format!("{} ({}) = {}\n", p.name, p.ty.show(&it.prog.meta), to_json(a, &it.prog).dump()));
    }
    if goal.ret == Type::Str {
        out.push_str("\nOUTPUT\nA JSON string (the text in double quotes).\n");
    } else {
        out.push_str(&format!("\nOUTPUT\nA JSON value of type {} with exactly this shape:\n{}\n", goal.ret.show(&it.prog.meta), shape_of(&goal.ret, &it.prog)));
    }
    out.push_str(&format!("\nCHECKS — every one must hold; `result` is your output:\n{}", checks_text(goal)));
    if !settings.context.is_empty() {
        out.push_str(&format!("\nCONTEXT\n{}\n", settings.context));
    }
    out.push_str("\nReply with the JSON value only.");
    out
}

/// Turn a model reply into a typed value, or explain why it cannot be used.
fn parse_reply(it: &Interp, goal: &GoalInfo, raw: &str) -> Result<Value, String> {
    let text = llm::strip_reasoning(raw);
    if goal.ret == Type::Str {
        // Plain text is acceptable for a `str` goal; a JSON string is unwrapped.
        return Ok(match Json::parse(text.trim()) {
            Ok(Json::Str(s)) => Value::str(s),
            _ => Value::str(text.trim()),
        });
    }
    let Some(j) = extract_json_lenient(&text) else {
        return Err(format!("the reply is not valid JSON (it starts with: {})", clip(text.trim(), 80)));
    };
    decode(&j, &goal.ret, &it.prog, "result")
}

fn err_value(it: &Interp, kind: &str, msg: String) -> Value {
    it.err(msg, kind)
}

fn solve_value(it: &Interp, gid: usize, args: Vec<Value>) -> R<Value> {
    let goal = &it.prog.goals[gid];
    let env = it.rt.ext.goals();
    let mut frame = goal_frame(goal, &args);
    let settings = match eval_settings(it, goal, &mut frame, env) {
        Ok(s) => s,
        Err(m) => return Ok(err_value(it, "goal_config", m)),
    };
    let inputs = inputs_json(it, goal, &args);
    let spec = fnv64(&goal.src);
    let key = fnv64(&format!("{}\n{}\n{}", goal.name, goal.src, inputs.dump()));
    let rel = format!("{}/{}.json", goal.name, key);

    // 1. Replay a frozen answer — re-measuring it, because the checks are the contract.
    if env.mode != FrozenMode::Resolve {
        if let Some(text) = env.project.read_frozen(&rel) {
            let replay = Json::parse(&text).ok().and_then(|doc| doc.get("output").cloned()).ok_or_else(|| "the frozen file is not valid".to_string()).and_then(|out| decode(&out, &goal.ret, &it.prog, "result"));
            match replay {
                Ok(v) => {
                    frame[goal.result_slot as usize] = v.clone();
                    let board = eval_checks(it, goal, &mut frame);
                    if board.met() {
                        env.say(format!("[goal {}] replayed frozen answer: {} — no model call", goal.name, board.summary()));
                        return Ok(Value::ok(v));
                    }
                    env.say(format!("[goal {}] frozen answer no longer satisfies the checks:\n{}", goal.name, board.render()));
                    if env.mode == FrozenMode::Frozen {
                        return Ok(err_value(it, "goal_unmet", format!("goal `{}`: the frozen answer fails {} check(s): {}", goal.name, board.total() - board.passed(), board.failed_lines().join(" | "))));
                    }
                }
                Err(m) => env.say(format!("[goal {}] ignoring frozen answer ({})", goal.name, m)),
            }
        }
    }
    if env.mode == FrozenMode::Frozen {
        return Ok(err_value(it, "goal_unfrozen", format!("goal `{}` has no frozen answer for these inputs, and --frozen forbids calling a model (expected frozen/{})", goal.name, rel)));
    }

    // 2. Ask, measure, feed back, repeat.
    let (provider, model) = match llm::resolve(settings.provider.as_deref(), &settings.model) {
        Ok(x) => x,
        Err(m) => return Ok(err_value(it, "goal_provider", format!("goal `{}`: {}", goal.name, m))),
    };
    let mut req = LlmRequest {
        system: VALUE_SYSTEM.to_string(),
        messages: vec![ChatMessage { role: "user", content: value_task(it, goal, &args, &settings) }],
        model: model.clone(),
        max_tokens: settings.max_tokens,
        temperature: settings.temperature,
        effort: settings.effort.clone(),
        timeout_ms: (settings.timeout * 1000.0) as u64,
        // Object-shaped results are decoded under a schema where the provider supports it.
        schema: match goal.ret {
            Type::Class(..) => schema_of(&goal.ret, &it.prog),
            _ => None,
        },
    };
    let mut best: Option<Scoreboard> = None;
    let mut spent: i64 = 0;
    for attempt in 1..=settings.attempts {
        let resp = match llm::complete(&provider, &req, &env.state) {
            Ok(r) => r,
            Err(m) => return Ok(err_value(it, "goal_provider", format!("goal `{}`: model call failed: {}", goal.name, m))),
        };
        spent += resp.input_tokens + resp.output_tokens;
        let (board, value) = match parse_reply(it, goal, &resp.text) {
            Ok(v) => {
                frame[goal.result_slot as usize] = v.clone();
                (eval_checks(it, goal, &mut frame), Some(v))
            }
            Err(m) => (Scoreboard::broken(m, goal.checks.len()), None),
        };
        env.log_attempt(&goal.name, "value", attempt, &req, &resp.text, &board);
        env.say(format!("[goal {}] attempt {}/{}: {}", goal.name, attempt, settings.attempts, board.summary()));
        if board.met() {
            let v = value.unwrap_or(Value::None);
            if settings.freeze {
                let doc = Json::obj(vec![
                    ("goal", Json::str(goal.name.clone())),
                    ("spec", Json::str(spec.clone())),
                    ("inputs", inputs.clone()),
                    ("output", to_json(&v, &it.prog)),
                    ("model", Json::str(resp.model.clone())),
                    ("provider", Json::str(provider.describe())),
                    ("attempts", Json::Int(attempt as i64)),
                    ("solved_at", Json::str(utc_timestamp())),
                    ("scoreboard", board.to_json()),
                ]);
                match env.project.write_frozen(&rel, &doc.pretty()) {
                    Ok(path) => env.say(format!("[goal {}] met — frozen to {}", goal.name, path)),
                    Err(m) => env.say(format!("[goal {}] met (not frozen: {})", goal.name, m)),
                }
            }
            return Ok(Value::ok(v));
        }
        for line in board.failed_lines() {
            env.say(format!("    ✗ {}", line.replace('\n', "\n      ")));
        }
        if !board.broken.is_empty() {
            env.say(format!("    ✗ {}", board.broken));
        }
        if best.as_ref().map(|b| board.better_than(b)).unwrap_or(true) {
            best = Some(board.clone());
        }
        if settings.budget > 0 && spent >= settings.budget {
            env.say(format!("[goal {}] token budget of {} exhausted after {} attempt(s)", goal.name, settings.budget, attempt));
            break;
        }
        req.messages.push(ChatMessage { role: "assistant", content: resp.text.clone() });
        req.messages.push(ChatMessage { role: "user", content: format!("{}\nFix the failed checks without breaking the ones that pass. Reply with the corrected JSON value only.", board.feedback()) });
    }
    let best = best.unwrap_or_default();
    let why = if best.broken.is_empty() { best.failed_lines().join(" | ") } else { best.broken.clone() };
    Ok(err_value(it, "goal_unmet", format!("goal `{}` was not met after {} attempt(s); best was {}: {}", goal.name, settings.attempts, best.summary(), why)))
}

/// Entry point for `CExpr::CallGoal`.
pub fn call_goal(it: &Interp, gid: usize, args: Vec<Value>, span: Span) -> R<Value> {
    let goal = &it.prog.goals[gid];
    match goal.mode {
        GoalMode::Code => match goal.impl_fn {
            Some(f) => Ok(it.call(f, args, &[], span)?.0),
            None => it.trap(span, format!("goal `{}` has no implementation yet — run `iris solve` (or `iris run` without --frozen) so a model can write it", goal.name)),
        },
        GoalMode::Value => solve_value(it, gid, args),
        GoalMode::Actions => crate::agent::solve_actions(it, gid, args),
    }
}

// ------------------------------------------------------------- code mode

pub const CODE_SYSTEM_TAIL: &str = "\n\nYou are implementing one function of an Iris program.\n\
Reply with exactly one fenced code block containing the complete function definition \
(plus helper functions if you need them) and nothing else.\n\
The compiler type-checks your code and runs the listed checks; you are told exactly what fails and asked again.";

/// The part of the primer that describes the language itself (without the goals section).
pub fn language_primer() -> String {
    let full = crate::driver::PRIMER;
    match full.find("## Goals") {
        Some(i) => full[..i].trim_end().to_string(),
        None => full.to_string(),
    }
}

pub fn code_task(prog: &Program, goal: &GoalInfo, context: &str, extra: &str) -> String {
    let params: Vec<String> = goal.params.iter().map(|p| format!("{}: {}", p.name, p.ty.show(&prog.meta))).collect();
    let mut out = format!("Implement this function so that every check passes.\n\nSIGNATURE (must match exactly)\ndef {}({}) -> {}:\n\nWHAT IT MUST DO\n{}\n", goal.name, params.join(", "), goal.ret.show(&prog.meta), goal.doc);
    if !context.is_empty() {
        out.push_str(&format!("\nDEFINITIONS YOU CAN USE (already part of the program)\n{}\n", context));
    }
    out.push_str(&format!("\nCHECKS — run by the compiler; all must pass:\n{}", checks_text(goal)));
    let allowed = crate::types::effects_show(goal.allowed_effects);
    out.push_str(&format!("\nALLOWED EFFECTS: {}{}\n", allowed, if goal.allowed_effects == 0 { " (no I/O of any kind: no fs, net, time, rand, llm)" } else { "" }));
    if !extra.is_empty() {
        out.push_str(&format!("\nCONTEXT\n{}\n", extra));
    }
    out.push_str("\nReply with one ```iris code block containing the function.");
    out
}

/// Run the checks of a code goal against the implementation compiled into `prog`.
pub fn verify_code_goal(it: &Interp, gid: usize, timeout_secs: f64) -> Scoreboard {
    let goal = &it.prog.goals[gid];
    if goal.impl_fn.is_none() {
        return Scoreboard::broken("no implementation", goal.checks.len());
    }
    it.deadline.set(Some(std::time::Instant::now() + std::time::Duration::from_secs_f64(timeout_secs)));
    let mut frame = goal_frame(goal, &[]);
    let board = eval_checks(it, goal, &mut frame);
    it.deadline.set(None);
    board
}
