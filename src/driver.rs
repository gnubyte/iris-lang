//! Project handling and the commands behind the CLI: compile, solve, run,
//! test, fix, build.

use crate::check::{check_program, CheckOutput};
use crate::diag::{self, Diag};
use crate::goal::{self, FrozenMode, GoalEnv, Scoreboard};
use crate::interp::{self, Interp, Outcome, Runtime, Unwind};
use crate::ir::{GoalMode, Program};
use crate::json::{extract_code, Json};
use crate::llm::{self, ChatMessage, LlmRequest};
use crate::rtext::Ext;
use crate::value::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

pub const PRIMER: &str = include_str!("primer.md");
const BUNDLE_MAGIC: &[u8; 8] = b"IRISBNDL";

/// Where a program's files live: on disk, or embedded in a built executable.
#[derive(Clone)]
pub struct Project {
    /// Path of the entry file as given to the loader.
    pub entry: String,
    /// Directory that holds `frozen/` and `.iris/` ("" for an embedded bundle).
    pub root: String,
    pub bundle: Option<Arc<HashMap<String, String>>>,
}

fn norm(path: &str) -> String {
    let p = path.replace('\\', "/");
    p.strip_prefix("./").unwrap_or(&p).to_string()
}

impl Project {
    pub fn from_entry(entry: &str) -> Project {
        let e = norm(entry);
        let root = match e.rfind('/') {
            Some(i) => e[..i].to_string(),
            None => ".".to_string(),
        };
        Project { entry: e, root, bundle: None }
    }

    pub fn from_bundle(files: HashMap<String, String>, entry: String) -> Project {
        Project { entry, root: String::new(), bundle: Some(Arc::new(files)) }
    }

    pub fn read(&self, path: &str) -> Option<String> {
        match &self.bundle {
            Some(files) => files.get(&norm(path)).cloned(),
            None => std::fs::read_to_string(path).ok().map(|t| t.replace("\r\n", "\n")),
        }
    }

    fn frozen_path(&self, rel: &str) -> String {
        if self.root.is_empty() {
            format!("frozen/{}", rel)
        } else {
            format!("{}/frozen/{}", self.root, rel)
        }
    }

    pub fn read_frozen(&self, rel: &str) -> Option<String> {
        self.read(&self.frozen_path(rel))
    }

    /// Write a frozen artifact; returns the path for display.
    pub fn write_frozen(&self, rel: &str, text: &str) -> Result<String, String> {
        if self.bundle.is_some() {
            return Err("this is a built executable; its frozen artifacts are read-only".to_string());
        }
        let path = self.frozen_path(rel);
        if let Some(i) = path.rfind('/') {
            std::fs::create_dir_all(&path[..i]).map_err(|e| format!("cannot create {}: {}", &path[..i], e))?;
        }
        std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {}", path, e))?;
        Ok(path)
    }

    /// Every file under `frozen/`, as (path relative to the project root, text).
    pub fn frozen_files(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        match &self.bundle {
            Some(files) => {
                for (k, v) in files.iter() {
                    if k.starts_with("frozen/") {
                        out.push((k.clone(), v.clone()));
                    }
                }
            }
            None => {
                fn walk(dir: &str, rel: &str, out: &mut Vec<(String, String)>) {
                    let Ok(rd) = std::fs::read_dir(dir) else { return };
                    for e in rd.filter_map(|e| e.ok()) {
                        let name = e.file_name().to_string_lossy().to_string();
                        let path = format!("{}/{}", dir, name);
                        let rel_path = format!("{}/{}", rel, name);
                        if e.path().is_dir() {
                            walk(&path, &rel_path, out);
                        } else if let Ok(text) = std::fs::read_to_string(&path) {
                            out.push((rel_path, text.replace("\r\n", "\n")));
                        }
                    }
                }
                walk(&self.frozen_path("").trim_end_matches('/').to_string(), "frozen", &mut out);
            }
        }
        out.sort();
        out
    }

    /// Frozen code-goal implementations: goal name -> source.
    pub fn frozen_code(&self) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for (path, text) in self.frozen_files() {
            let rest = &path["frozen/".len()..];
            if !rest.contains('/') {
                if let Some(name) = rest.strip_suffix(".iris") {
                    out.insert(name.to_string(), text);
                }
            }
        }
        out
    }
}

/// Compile the project. Frozen goal implementations are included unless
/// excluded; `extra` supplies candidate implementations (goal name -> source).
pub fn compile(project: &Project, extra: &HashMap<String, String>, exclude: &[String]) -> CheckOutput {
    let mut impls = project.frozen_code();
    for name in exclude {
        impls.remove(name);
    }
    for (k, v) in extra {
        impls.insert(k.clone(), v.clone());
    }
    let loader = |p: &str| project.read(p);
    let mut out = check_program(&project.entry, &loader, &impls);
    // In an ahead-of-time compiled executable: run machine code for every
    // function that was compiled from exactly these sources.
    crate::native::attach(&mut out.program);
    out
}

fn print_errors(out: &CheckOutput) {
    for d in out.diags.iter().filter(|d| d.is_error()) {
        eprintln!("{}", diag::render_human(d, &out.program.sources));
    }
}

/// Errors that belong to the program itself (not to model-written implementations).
fn program_errors(out: &CheckOutput) -> Vec<&Diag> {
    out.diags.iter().filter(|d| d.is_error() && !out.impl_files.contains_key(&d.span.file)).collect()
}

fn impl_errors<'a>(out: &'a CheckOutput, goal: &str) -> Vec<&'a Diag> {
    out.diags.iter().filter(|d| d.is_error() && out.impl_files.get(&d.span.file).map(|g| g == goal).unwrap_or(false)).collect()
}

pub fn new_interp(prog: Arc<Program>, env: GoalEnv, args: Vec<String>) -> Interp {
    let rt = Arc::new(Runtime::new(prog.global_names.len(), args, Ext::new(env)));
    Interp::new(prog, rt)
}

/// Interpreter for build-time checks: output captured, no model calls, constants initialised.
fn checking_interp(prog: Arc<Program>, project: &Project) -> Result<Interp, String> {
    let env = GoalEnv::new(project.clone(), FrozenMode::Frozen, None, None);
    let it = new_interp(prog, env, Vec::new());
    let _ = it.rt.capture();
    for init in it.prog.const_inits.clone() {
        match it.call(init, Vec::new(), &[], Default::default()) {
            Ok(_) => {}
            Err(Unwind::Trap(t)) => return Err(format!("a module-level constant could not be initialised: {}", t.msg)),
            Err(_) => {}
        }
    }
    Ok(it)
}

fn verify(out_prog: &Arc<Program>, project: &Project, gid: usize, timeout: f64) -> Scoreboard {
    match checking_interp(out_prog.clone(), project) {
        Ok(it) => goal::verify_code_goal(&it, gid, timeout),
        Err(m) => Scoreboard::broken(m, out_prog.goals[gid].checks.len()),
    }
}

/// Definitions a model may use when implementing a goal: the program's classes, enums and function signatures.
fn module_context(out: &CheckOutput, goal_name: &str) -> String {
    let prog = &out.program;
    let prelude_classes = ["Error", "Response", "Request", "Server", "ProcResult", "Page"];
    let mut text = String::new();
    for c in &prog.meta.classes {
        if prelude_classes.contains(&c.name.as_str()) {
            continue;
        }
        let brackets = |tparams: &[String]| if tparams.is_empty() { String::new() } else { format!("[{}]", tparams.join(", ")) };
        text.push_str(&format!("class {}{}:\n", c.name, brackets(&c.tparams)));
        for f in &c.fields {
            text.push_str(&format!("    {}: {}\n", f.name, f.ty.show_with(&prog.meta, &c.tparams)));
        }
    }
    for i in &prog.meta.ifaces {
        text.push_str(&format!("interface {}:\n", i.name));
        for m in &i.methods {
            let sig = &out.sigs[m.func as usize];
            let params: Vec<String> = sig.params.iter().enumerate().map(|(k, p)| if k == 0 { format!("{}self", if p.is_mut { "mut " } else { "" }) } else { format!("{}{}: {}", if p.is_mut { "mut " } else { "" }, p.name, p.ty.show(&prog.meta)) }).collect();
            let uses = if sig.declared_fx == 0 { String::new() } else { format!(" uses {}", crate::types::effects_show(sig.declared_fx)) };
            text.push_str(&format!("    def {}({}) -> {}{}\n", m.name, params.join(", "), sig.ret.show(&prog.meta), uses));
        }
    }
    for e in &prog.meta.enums {
        let brackets = if e.tparams.is_empty() { String::new() } else { format!("[{}]", e.tparams.join(", ")) };
        text.push_str(&format!("enum {}{}:\n", e.name, brackets));
        for v in &e.variants {
            if v.fields.is_empty() {
                text.push_str(&format!("    {}\n", v.name));
            } else {
                let fs: Vec<String> = v.fields.iter().map(|(n, t)| format!("{}: {}", n, t.show_with(&prog.meta, &e.tparams))).collect();
                text.push_str(&format!("    {}({})\n", v.name, fs.join(", ")));
            }
        }
    }
    let mut count = 0;
    for (fid, sig) in out.sigs.iter().enumerate() {
        let user = sig.def.is_some() && sig.builtin.is_none() && sig.module != 0 && !sig.is_root && !sig.is_abstract && !out.impl_files.contains_key(&sig.span.file);
        if !user || sig.name == goal_name || count >= 40 {
            continue;
        }
        let names = &sig.tparam_names;
        let params: Vec<String> = sig.params.iter().map(|p| format!("{}{}: {}", if p.is_mut { "mut " } else { "" }, p.name, p.ty.show_with(&prog.meta, names))).collect();
        let fx = out.effects[fid];
        let uses = if fx == 0 { String::new() } else { format!(" uses {}", crate::types::effects_show(fx)) };
        // A function's own type parameters (a method's class parameters show in the type of `self`).
        let own = match sig.def.as_ref().map(|d| d.type_params.len()).unwrap_or(0) {
            0 => String::new(),
            n => format!("[{}]", names[names.len() - n.min(names.len())..].join(", ")),
        };
        text.push_str(&format!("def {}{}({}) -> {}{}\n", sig.name, own, params.join(", "), sig.ret.show_with(&prog.meta, names), uses));
        count += 1;
    }
    text
}

/// Apply the compiler's safe fixes to a candidate implementation until none remain.
fn autofix(project: &Project, goal_name: &str, code: String) -> (String, usize) {
    let mut code = code;
    let mut total = 0;
    for _ in 0..5 {
        let mut extra = HashMap::new();
        extra.insert(goal_name.to_string(), code.clone());
        let out = compile(project, &extra, &[]);
        let Some((&file, _)) = out.impl_files.iter().find(|(_, g)| g.as_str() == goal_name) else { break };
        let diags: Vec<Diag> = out.diags.iter().filter(|d| d.span.file == file).cloned().collect();
        let (next, applied) = diag::apply_fixes(&code, &diags, file, true);
        if applied == 0 || next == code {
            break;
        }
        total += applied;
        code = next;
    }
    (code, total)
}

/// Ask a model to implement a code goal; loop until its checks pass. Freezes the result.
pub fn solve_code_goal(env: &GoalEnv, goal_name: &str) -> Result<(), String> {
    let project = &env.project;
    let exclude = vec![goal_name.to_string()];
    let base = compile(project, &HashMap::new(), &exclude);
    if !program_errors(&base).is_empty() {
        print_errors(&base);
        return Err("the program has errors; fix them before solving goals".to_string());
    }
    let gid = base.program.goal_by_name(goal_name).ok_or_else(|| format!("no goal named `{}`", goal_name))?;
    let context = module_context(&base, goal_name);
    let base_prog = Arc::new(base.program);
    let goal = base_prog.goals[gid].clone();
    let settings = {
        let it = checking_interp(base_prog.clone(), project)?;
        let mut frame = goal::goal_frame(&goal, &[]);
        goal::eval_settings(&it, &goal, &mut frame, env)?
    };
    let (provider, model) = llm::resolve(settings.provider.as_deref(), &settings.model).map_err(|m| format!("goal `{}`: {}", goal_name, m))?;
    let mut req = LlmRequest {
        system: format!("{}{}", goal::language_primer(), goal::CODE_SYSTEM_TAIL),
        messages: vec![ChatMessage { role: "user", content: goal::code_task(&base_prog, &goal, &context, &settings.context) }],
        model,
        max_tokens: settings.max_tokens,
        temperature: settings.temperature,
        effort: settings.effort.clone(),
        timeout_ms: (settings.timeout * 1000.0) as u64,
        schema: None,
    };
    let mut last = Scoreboard::default();
    let mut stat = goal::SolveStat { goal: goal_name.to_string(), met: false, attempts: 0, first_compiled: false, autofixes: 0 };
    for attempt in 1..=settings.attempts {
        let resp = match llm::complete(&provider, &req, &env.state) {
            Ok(r) => r,
            Err(m) => {
                env.stats.lock().unwrap().push(stat);
                return Err(format!("goal `{}`: model call failed: {}", goal_name, m));
            }
        };
        let (code, fixes) = autofix(project, goal_name, extract_code(&llm::strip_reasoning(&resp.text)));
        stat.attempts = attempt;
        stat.autofixes += fixes;
        let mut extra = HashMap::new();
        extra.insert(goal_name.to_string(), code.clone());
        let out = compile(project, &extra, &[]);
        let errs = impl_errors(&out, goal_name);
        if attempt == 1 {
            stat.first_compiled = errs.is_empty();
        }
        let board = if !errs.is_empty() {
            let text: Vec<String> = errs.iter().map(|d| diag::render_human(d, &out.program.sources)).collect();
            Scoreboard::broken(format!("the code does not compile:\n{}", text.join("\n")), goal.checks.len())
        } else if !program_errors(&out).is_empty() {
            print_errors(&out);
            return Err("the program has errors; fix them before solving goals".to_string());
        } else {
            let prog = Arc::new(out.program);
            verify(&prog, project, gid, settings.timeout.min(20.0))
        };
        env.log_attempt(goal_name, "code", attempt, &req, &resp.text, &board);
        env.say(format!("[goal {}] attempt {}/{}: {}", goal_name, attempt, settings.attempts, board.summary()));
        if board.met() {
            let header = format!(
                "# iris:frozen goal={} spec={} model={} attempts={} solved={}\n# Written by a model, verified by the {} check(s) of the goal. Regenerate with `iris solve --resolve`.\n",
                goal_name,
                goal::fnv64(&goal.src),
                resp.model,
                attempt,
                goal::utc_timestamp(),
                goal.checks.len()
            );
            let path = project.write_frozen(&format!("{}.iris", goal_name), &format!("{}{}\n", header, code.trim_end()))?;
            env.say(format!("[goal {}] met — implementation frozen to {}", goal_name, path));
            stat.met = true;
            env.stats.lock().unwrap().push(stat);
            return Ok(());
        }
        if board.broken.is_empty() {
            for line in board.failed_lines() {
                env.say(format!("    ✗ {}", line.replace('\n', "\n      ")));
            }
        } else {
            env.say(format!("    ✗ {}", board.broken.lines().take(6).collect::<Vec<_>>().join("\n      ")));
        }
        req.messages.push(ChatMessage { role: "assistant", content: resp.text.clone() });
        req.messages.push(ChatMessage { role: "user", content: format!("{}\nReply with the corrected function in one ```iris code block.", board.feedback()) });
        last = board;
    }
    let why = if last.broken.is_empty() { last.failed_lines().join(" | ") } else { last.broken.lines().next().unwrap_or("").to_string() };
    env.stats.lock().unwrap().push(stat);
    Err(format!("goal `{}` was not met after {} attempt(s); last result {}: {}", goal_name, settings.attempts, last.summary(), why))
}

/// Compile, drop stale frozen implementations, verify the rest, and (if allowed) solve what is missing.
pub fn prepare(env: &GoalEnv, allow_solve: bool) -> Result<CheckOutput, ()> {
    let project = &env.project;
    let none = HashMap::new();
    let mut exclude: Vec<String> = Vec::new();
    if env.mode == FrozenMode::Resolve {
        exclude = project.frozen_code().keys().cloned().collect();
    }
    let mut out = compile(project, &none, &exclude);
    // Frozen implementations that no longer compile are stale.
    let broken: HashSet<String> = out.diags.iter().filter(|d| d.is_error()).filter_map(|d| out.impl_files.get(&d.span.file).cloned()).collect();
    if !broken.is_empty() {
        for g in &broken {
            env.say(format!("[goal {}] the frozen implementation no longer compiles against this program", g));
        }
        exclude.extend(broken);
        out = compile(project, &none, &exclude);
    }
    if !program_errors(&out).is_empty() {
        print_errors(&out);
        return Err(());
    }
    // Compile = verify: every frozen implementation must still pass its goal's checks.
    let prog = Arc::new(out.program.clone());
    let mut failed = Vec::new();
    for (gid, g) in prog.goals.iter().enumerate() {
        if g.mode == GoalMode::Code && g.impl_fn.is_some() {
            let board = verify(&prog, project, gid, 20.0);
            if !board.met() {
                env.say(format!("[goal {}] the frozen implementation fails its checks:\n{}", g.name, board.render()));
                failed.push(g.name.clone());
            }
        }
    }
    if !failed.is_empty() {
        exclude.extend(failed);
        out = compile(project, &none, &exclude);
    }
    let unsolved: Vec<String> = out.program.goals.iter().filter(|g| g.mode == GoalMode::Code && g.impl_fn.is_none()).map(|g| g.name.clone()).collect();
    if unsolved.is_empty() {
        return Ok(out);
    }
    if !allow_solve || env.mode == FrozenMode::Frozen {
        eprintln!("error: {} code goal(s) have no valid frozen implementation: {}", unsolved.len(), unsolved.join(", "));
        eprintln!("  run `iris solve {}` (needs a model) to write and freeze them", project.entry);
        return Err(());
    }
    let mut unmet = 0;
    for name in &unsolved {
        if let Err(m) = solve_code_goal(env, name) {
            eprintln!("error: {}", m);
            unmet += 1;
        }
    }
    if unmet > 0 {
        return Err(());
    }
    let out = compile(project, &none, &[]);
    if diag::has_errors(&out.diags) {
        print_errors(&out);
        return Err(());
    }
    Ok(out)
}

fn report_usage(env: &GoalEnv) {
    let calls = *env.state.calls.lock().unwrap();
    if calls > 0 {
        env.say(format!("[iris] {} model call(s), ~{} input / ~{} output tokens", calls, env.state.input_tokens.lock().unwrap(), env.state.output_tokens.lock().unwrap()));
    }
}

pub fn finish_outcome(outcome: Outcome) -> i32 {
    match outcome {
        Outcome::Ok => 0,
        Outcome::Error(msg) => {
            eprintln!("error: {}", msg);
            1
        }
        Outcome::Trap(report) => {
            eprint!("{}", report);
            2
        }
        Outcome::Exit(code) => code,
    }
}

pub fn cmd_run(env: GoalEnv, args: Vec<String>) -> i32 {
    let out = match prepare(&env, true) {
        Ok(o) => o,
        Err(()) => return 1,
    };
    // `iris run` is tiered. A program runs in the interpreter the first time (no waiting);
    // if that took long enough to matter, it is compiled to machine code in the background,
    // and the next run of the same sources uses the compiled build.
    #[cfg(not(target_arch = "wasm32"))]
    let tier = Tier::of(&env, &out);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(code) = tier.as_ref().and_then(|t| t.run_compiled(&args)) {
        return code;
    }
    let started = std::time::Instant::now();
    let app_fns = pure_app(&out);
    let it = new_interp(Arc::new(out.program), env, args);
    let outcome = interp::run_program(&it);
    if let (Some(fns), Outcome::Ok) = (app_fns, &outcome) {
        let code = crate::app::serve_app(&it, fns, 0, true);
        crate::rtext::shutdown(&it);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(t) = &tier {
            t.compile_for_next_time(started.elapsed().as_secs_f64());
        }
        return code;
    }
    crate::rtext::shutdown(&it);
    report_usage(it.rt.ext.goals());
    #[cfg(not(target_arch = "wasm32"))]
    if let (Some(t), Outcome::Ok) = (&tier, &outcome) {
        t.compile_for_next_time(started.elapsed().as_secs_f64());
    }
    finish_outcome(outcome)
}

/// The compiled tier of `iris run`: where this program's machine-code build lives.
#[cfg(not(target_arch = "wasm32"))]
struct Tier {
    entry: String,
    dir: std::path::PathBuf,
    verbose: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Tier {
    /// Runs shorter than this are not worth compiling for.
    const WORTH_IT_SECS: f64 = 0.3;

    /// `None` when the compiled build could behave differently from `iris run`: a program
    /// with value or action goals may call a model and write new frozen artifacts, which a
    /// built executable never does. `IRIS_AOT=off` turns the tier off; `IRIS_AOT=verbose`
    /// says on stderr when it is used.
    fn of(env: &GoalEnv, out: &CheckOutput) -> Option<Tier> {
        let setting = std::env::var("IRIS_AOT").unwrap_or_default();
        if setting == "off" || setting == "0" || env.project.bundle.is_some() {
            return None;
        }
        if !out.program.goals.iter().all(|g| g.mode == GoalMode::Code) {
            return None;
        }
        let dir = crate::aot::run_cache_dir(crate::native::fingerprint(&out.program.sources));
        Some(Tier { entry: env.project.entry.clone(), dir, verbose: setting == "verbose" })
    }

    /// Run the compiled build of exactly these sources, if there is one.
    fn run_compiled(&self, args: &[String]) -> Option<i32> {
        let exe = self.dir.join(crate::aot::run_cache_exe());
        if !exe.exists() {
            return None;
        }
        if self.verbose {
            eprintln!("[iris] running the compiled build ({})", exe.display());
        }
        let status = std::process::Command::new(&exe).args(args).status().ok()?;
        Some(status.code().unwrap_or(70))
    }

    /// Start a background compile (`iris __warm`) unless one is running, one failed for
    /// these sources, or the run was too short to matter.
    fn compile_for_next_time(&self, ran_secs: f64) {
        if ran_secs < Self::WORTH_IT_SECS || self.dir.join("error.txt").exists() {
            return;
        }
        let marker = self.dir.join("building");
        if let Ok(meta) = std::fs::metadata(&marker) {
            let fresh = meta.modified().ok().and_then(|t| t.elapsed().ok()).map(|d| d.as_secs() < 600).unwrap_or(false);
            if fresh {
                return;
            }
        }
        if std::fs::create_dir_all(&self.dir).is_err() || std::fs::write(&marker, b"").is_err() {
            return;
        }
        let Ok(me) = std::env::current_exe() else { return };
        let mut cmd = std::process::Command::new(me);
        cmd.arg("__warm").arg(&self.entry).arg(&self.dir);
        cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashes up
        }
        if cmd.spawn().is_ok() && self.verbose {
            eprintln!("[iris] compiling this program in the background for the next run");
        }
    }
}

/// Internal (`iris __warm <entry> <cache dir>`): compile a program for later `iris run`s.
/// Runs detached with no console, so every outcome is recorded in the cache folder.
#[cfg(not(target_arch = "wasm32"))]
pub fn cmd_warm(entry: &str, dir: &str) -> i32 {
    let dir = std::path::PathBuf::from(dir);
    let fail = |message: String| -> i32 {
        let _ = std::fs::write(dir.join("error.txt"), message);
        let _ = std::fs::remove_file(dir.join("building"));
        1
    };
    let project = Project::from_entry(entry);
    let out = compile(&project, &HashMap::new(), &[]);
    if diag::has_errors(&out.diags) {
        let _ = std::fs::remove_file(dir.join("building"));
        return 1; // the sources changed since the run that asked for this: nothing to record
    }
    // Bundle the files under the paths `iris run` sees, so reports name the same files.
    let mut files: Vec<(String, String)> = out.program.sources.files.iter().filter(|f| !f.path.starts_with('<')).map(|f| (norm(&f.path), f.text.clone())).collect();
    let goals: Vec<&str> = out.program.goals.iter().map(|g| g.name.as_str()).collect();
    for (path, text) in project.frozen_files() {
        let rest = &path["frozen/".len()..];
        let owner = rest.split(['/', '.']).next().unwrap_or("");
        if goals.contains(&owner) {
            files.push((path, text));
        }
    }
    let doc = Json::obj(vec![
        ("entry", Json::str(project.entry.clone())),
        ("iris", Json::str(env!("CARGO_PKG_VERSION"))),
        ("files", Json::Obj(files.iter().map(|(k, v)| (k.clone(), Json::str(v.clone()))).collect())),
    ]);
    let bundle_text = doc.dump();
    let Some(bundled) = bundle_project(&bundle_text) else { return fail("could not bundle the program".to_string()) };
    let again = compile(&bundled, &HashMap::new(), &[]);
    if diag::has_errors(&again.diags) {
        return fail("the bundled program does not check (a file outside the project folder?)".to_string());
    }
    let generated = crate::aot::generate(&again.program, crate::native::fingerprint(&again.program.sources));
    let main_rs = dir.join("main.rs");
    if let Err(e) = std::fs::write(&main_rs, &generated.source).and_then(|_| std::fs::write(dir.join("bundle.json"), &bundle_text)) {
        return fail(format!("cannot write the generated source: {}", e));
    }
    let rlib = match crate::aot::ensure_runtime(None) {
        Ok(p) => p,
        Err(m) => return fail(m),
    };
    let staged = dir.join(if cfg!(windows) { "program-new.exe" } else { "program-new" });
    if let Err(m) = crate::aot::compile_program(&main_rs, &staged.to_string_lossy(), &rlib, None) {
        return fail(m);
    }
    if let Err(e) = std::fs::rename(&staged, dir.join(crate::aot::run_cache_exe())) {
        return fail(format!("cannot install the compiled program: {}", e));
    }
    let _ = std::fs::remove_file(dir.join("building"));
    crate::aot::prune_run_cache(40);
    0
}

/// A program that is nothing but an app (init/update/view, no `main`, no top-level code).
fn pure_app(out: &CheckOutput) -> Option<crate::app::AppFns> {
    if out.program.main_fn.is_some() || out.program.entry_has_code {
        return None;
    }
    crate::app::find_app(out).ok()
}

/// Table of how each code goal went: the built-in measure of how fluently a model writes Iris.
fn solve_report(env: &GoalEnv, json: bool) {
    let stats = env.stats.lock().unwrap().clone();
    if stats.is_empty() {
        return;
    }
    let n = stats.len();
    let met = stats.iter().filter(|s| s.met).count();
    let first_try = stats.iter().filter(|s| s.met && s.attempts == 1).count();
    let first_compiled = stats.iter().filter(|s| s.first_compiled).count();
    let fixes: usize = stats.iter().map(|s| s.autofixes).sum();
    let attempts: usize = stats.iter().map(|s| s.attempts).sum();
    if json {
        let rows: Vec<Json> = stats
            .iter()
            .map(|s| {
                Json::obj(vec![
                    ("goal", Json::str(s.goal.clone())),
                    ("met", Json::Bool(s.met)),
                    ("attempts", Json::Int(s.attempts as i64)),
                    ("first_reply_compiled", Json::Bool(s.first_compiled)),
                    ("autofixes", Json::Int(s.autofixes as i64)),
                ])
            })
            .collect();
        println!(
            "{}",
            Json::obj(vec![
                ("goals", Json::Int(n as i64)),
                ("met", Json::Int(met as i64)),
                ("met_on_first_attempt", Json::Int(first_try as i64)),
                ("first_reply_compiled", Json::Int(first_compiled as i64)),
                ("model_calls", Json::Int(attempts as i64)),
                ("autofixes", Json::Int(fixes as i64)),
                ("results", Json::Arr(rows)),
            ])
            .pretty()
        );
        return;
    }
    println!("\n{:<26} {:>8} {:>9} {:>15} {:>10}", "goal", "result", "attempts", "1st compiled", "autofixes");
    for s in &stats {
        println!("{:<26} {:>8} {:>9} {:>15} {:>10}", s.goal, if s.met { "met" } else { "UNMET" }, s.attempts, if s.first_compiled { "yes" } else { "no" }, s.autofixes);
    }
    println!(
        "\n{}/{} goals met | {} on the first attempt ({:.0}%) | first reply compiled: {}/{} | {} model call(s) | {} mechanical fix(es) applied by the compiler",
        met,
        n,
        first_try,
        100.0 * first_try as f64 / n as f64,
        first_compiled,
        n,
        attempts,
        fixes
    );
}

/// `iris app`: run an init/update/view program as a desktop app.
pub fn cmd_app(env: GoalEnv, port: u16, window: bool) -> i32 {
    let out = match prepare(&env, true) {
        Ok(o) => o,
        Err(()) => return 1,
    };
    let fns = match crate::app::find_app(&out) {
        Ok(f) => f,
        Err(m) => {
            eprintln!("error: {}", m);
            return 1;
        }
    };
    let it = new_interp(Arc::new(out.program), env, Vec::new());
    // Module-level code (constants) runs first, exactly as in `iris run`.
    for init in it.prog.inits.clone() {
        if let Err(Unwind::Trap(t)) = it.call(init, Vec::new(), &[], Default::default()) {
            eprint!("{}", it.render_trap(&t));
            return 2;
        }
    }
    let code = crate::app::serve_app(&it, fns, port, window);
    crate::rtext::shutdown(&it);
    code
}

pub fn cmd_solve(env: GoalEnv, json: bool) -> i32 {
    let result = prepare(&env, true);
    solve_report(&env, json);
    match result {
        Ok(out) => {
            let code_goals: Vec<&str> = out.program.goals.iter().filter(|g| g.mode == GoalMode::Code).map(|g| g.name.as_str()).collect();
            if code_goals.is_empty() {
                println!("no code goals to solve (value and action goals are solved when they are called)");
            } else {
                println!("ok: {} code goal(s) solved and verified: {}", code_goals.len(), code_goals.join(", "));
            }
            report_usage(&env);
            0
        }
        Err(()) => 1,
    }
}

pub fn cmd_check(project: &Project, json: bool, show_effects: bool) -> i32 {
    let out = compile(project, &HashMap::new(), &[]);
    let diags: Vec<&Diag> = out.diags.iter().filter(|d| !out.impl_files.contains_key(&d.span.file)).collect();
    let errors = diags.iter().filter(|d| d.is_error()).count();
    let stale: HashSet<&String> = out.diags.iter().filter(|d| d.is_error()).filter_map(|d| out.impl_files.get(&d.span.file)).collect();
    let unsolved: Vec<&str> = out.program.goals.iter().filter(|g| g.mode == GoalMode::Code && (g.impl_fn.is_none() || stale.contains(&g.name))).map(|g| g.name.as_str()).collect();
    if json {
        let mut pairs = vec![
            ("ok", Json::Bool(errors == 0)),
            ("errors", Json::Int(errors as i64)),
            ("diagnostics", Json::Arr(diags.iter().map(|d| diag::to_json(d, &out.program.sources)).collect())),
            ("unsolved_goals", Json::Arr(unsolved.iter().map(|s| Json::str(*s)).collect())),
        ];
        if show_effects {
            pairs.push(("effects", effects_json(&out)));
        }
        println!("{}", Json::obj(pairs).pretty());
    } else {
        for d in &diags {
            eprintln!("{}", diag::render_human(d, &out.program.sources));
        }
        if show_effects {
            print_effects(&out);
        }
        if errors == 0 {
            println!("ok: no errors");
            if !unsolved.is_empty() {
                println!("note: {} code goal(s) not solved yet: {} (run `iris solve`)", unsolved.len(), unsolved.join(", "));
            }
        } else {
            let fixable = diags.iter().filter(|d| d.fixes.iter().any(|f| f.safe)).count();
            eprintln!("{} error{}{}", errors, if errors == 1 { "" } else { "s" }, if fixable > 0 { format!(" ({} fixable automatically with `iris fix`)", fixable) } else { String::new() });
        }
    }
    if errors == 0 {
        0
    } else {
        1
    }
}

fn user_functions(out: &CheckOutput) -> Vec<(usize, &crate::check::FnSig)> {
    out.sigs.iter().enumerate().filter(|(_, s)| s.def.is_some() && s.builtin.is_none() && s.module != 0 && !s.is_root).collect()
}

fn effects_json(out: &CheckOutput) -> Json {
    Json::Arr(user_functions(out).into_iter().map(|(fid, s)| Json::obj(vec![("function", Json::str(s.name.clone())), ("effects", Json::arr_of_strs(&crate::types::effect_list(out.effects[fid]).iter().map(|e| e.to_string()).collect::<Vec<_>>()))])).collect())
}

fn print_effects(out: &CheckOutput) {
    println!("effects:");
    for (fid, s) in user_functions(out) {
        println!("  {:<28} {}", s.name, crate::types::effects_show(out.effects[fid]));
    }
    for g in &out.program.goals {
        println!("  goal {:<23} model may use: {}", g.name, crate::types::effects_show(g.allowed_effects));
    }
}

/// Apply every safe fix, re-check, and repeat until nothing changes.
pub fn cmd_fix(project: &Project, dry_run: bool) -> i32 {
    let mut total = 0usize;
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    for _round in 0..10 {
        let overlay = texts.clone();
        let loader = |p: &str| overlay.get(p).cloned().or_else(|| project.read(p));
        let impls = project.frozen_code();
        let out = check_program(&project.entry, &loader, &impls);
        let mut applied_this_round = 0;
        for (id, file) in out.program.sources.files.iter().enumerate() {
            if file.path.starts_with('<') {
                continue; // prelude and goal implementations
            }
            let (next, n) = diag::apply_fixes(&file.text, &out.diags, id as u16, true);
            if n > 0 && next != file.text {
                applied_this_round += n;
                texts.insert(file.path.clone(), next);
            }
        }
        total += applied_this_round;
        if applied_this_round == 0 {
            break;
        }
    }
    for (path, text) in &texts {
        if dry_run {
            println!("--- {} (after fixes)\n{}", path, text);
        } else if let Err(e) = std::fs::write(path, text) {
            eprintln!("error: cannot write {}: {}", path, e);
            return 1;
        }
    }
    let overlay = texts.clone();
    let loader = |p: &str| overlay.get(p).cloned().or_else(|| project.read(p));
    let out = check_program(&project.entry, &loader, &project.frozen_code());
    let remaining: Vec<&Diag> = out.diags.iter().filter(|d| d.is_error() && !out.impl_files.contains_key(&d.span.file)).collect();
    println!("{} {} fix{}{}", if dry_run { "would apply" } else { "applied" }, total, if total == 1 { "" } else { "es" }, if texts.is_empty() { String::new() } else { format!(" in {} file(s)", texts.len()) });
    if remaining.is_empty() {
        println!("ok: no errors");
        0
    } else {
        for d in &remaining {
            eprintln!("{}", diag::render_human(d, &out.program.sources));
        }
        eprintln!("{} error(s) need a decision the compiler cannot make for you", remaining.len());
        1
    }
}

pub fn cmd_test(env: GoalEnv, json: bool) -> i32 {
    let allow_solve = env.mode != FrozenMode::Frozen;
    let out = match prepare(&env, allow_solve) {
        Ok(o) => o,
        Err(()) => return 1,
    };
    let project = env.project.clone();
    let prog = Arc::new(out.program);
    let it = new_interp(prog.clone(), env, Vec::new());
    let mut results: Vec<(String, bool, String)> = Vec::new();
    let mut init_error = None;
    let prev = it.rt.capture();
    for init in prog.const_inits.clone() {
        if let Err(Unwind::Trap(t)) = it.call(init, Vec::new(), &[], Default::default()) {
            init_error = Some(it.render_trap(&t));
        }
    }
    let _ = it.rt.restore(prev);
    if let Some(e) = init_error {
        eprintln!("error: module-level constants could not be initialised:\n{}", e);
        return 1;
    }
    for t in &prog.tests {
        let prev = it.rt.capture();
        let r = it.call(t.func, Vec::new(), &[], t.span);
        let printed = it.rt.restore(prev);
        let (ok, mut detail) = match r {
            Ok((Value::Err(e), _)) => (false, format!("returned an error: {}", it.show(&e.field(0)))),
            Ok(_) => (true, String::new()),
            Err(Unwind::Trap(t)) => (false, it.render_trap(&t)),
            Err(Unwind::Exit(code)) => (false, format!("called exit({})", code)),
            Err(Unwind::Return(_)) => (true, String::new()),
        };
        if !ok && !printed.is_empty() {
            detail.push_str(&format!("\n  output:\n{}", printed));
        }
        results.push((format!("test \"{}\"", t.name), ok, detail));
    }
    // Code goals are verified like tests.
    for (gid, g) in prog.goals.iter().enumerate() {
        if g.mode == GoalMode::Code {
            let board = verify(&prog, &project, gid, 20.0);
            results.push((format!("goal {} ({} checks)", g.name, g.checks.len()), board.met(), if board.met() { String::new() } else { board.render() }));
        }
    }
    crate::rtext::shutdown(&it);
    let failed = results.iter().filter(|r| !r.1).count();
    if json {
        let arr: Vec<Json> = results.iter().map(|(n, ok, d)| Json::obj(vec![("name", Json::str(n.clone())), ("pass", Json::Bool(*ok)), ("detail", Json::str(d.clone()))])).collect();
        println!("{}", Json::obj(vec![("ok", Json::Bool(failed == 0)), ("passed", Json::Int((results.len() - failed) as i64)), ("failed", Json::Int(failed as i64)), ("results", Json::Arr(arr))]).pretty());
    } else {
        for (name, ok, detail) in &results {
            println!("{} {}", if *ok { "pass" } else { "FAIL" }, name);
            if !ok {
                for line in detail.lines() {
                    println!("     {}", line);
                }
            }
        }
        println!("{} passed, {} failed", results.len() - failed, failed);
    }
    if failed == 0 {
        0
    } else {
        1
    }
}

// --------------------------------------------------------------- bundles

/// Files that make up the program: sources (relative to the project root) plus frozen artifacts.
fn bundle_files(project: &Project, out: &CheckOutput) -> (String, Vec<(String, String)>) {
    let root_prefix = if project.root == "." || project.root.is_empty() { String::new() } else { format!("{}/", project.root) };
    let rel = |p: &str| -> String {
        let p = norm(p);
        p.strip_prefix(&root_prefix).unwrap_or(&p).to_string()
    };
    let mut files = Vec::new();
    for f in &out.program.sources.files {
        if !f.path.starts_with('<') {
            files.push((rel(&f.path), f.text.clone()));
        }
    }
    // Only the artifacts of this program's goals (a project folder may hold several programs).
    let goals: Vec<&str> = out.program.goals.iter().map(|g| g.name.as_str()).collect();
    for (path, text) in project.frozen_files() {
        let rest = &path["frozen/".len()..];
        let owner = rest.split(['/', '.']).next().unwrap_or("");
        if goals.contains(&owner) {
            files.push((path, text));
        }
    }
    (rel(&project.entry), files)
}

/// Build a standalone executable: this runtime + the checked program + its frozen artifacts.
pub fn cmd_build(env: GoalEnv, output: &str) -> i32 {
    let out = match prepare(&env, env.mode != FrozenMode::Frozen) {
        Ok(o) => o,
        Err(()) => return 1,
    };
    let (entry, files) = bundle_files(&env.project, &out);
    let doc = Json::obj(vec![
        ("entry", Json::str(entry)),
        ("built", Json::str(goal::utc_timestamp())),
        ("iris", Json::str(env!("CARGO_PKG_VERSION"))),
        ("files", Json::Obj(files.iter().map(|(k, v)| (k.clone(), Json::str(v.clone()))).collect())),
    ]);
    let payload = doc.dump().into_bytes();
    let exe = match std::env::current_exe().and_then(std::fs::read) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: cannot read the iris executable: {}", e);
            return 1;
        }
    };
    // If we are ourselves a built program, strip our own payload first.
    let base = match read_trailer(&exe) {
        Some((start, _)) => &exe[..start],
        None => &exe[..],
    };
    let mut bytes = base.to_vec();
    bytes.extend_from_slice(&payload);
    bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    bytes.extend_from_slice(BUNDLE_MAGIC);
    if let Err(e) = std::fs::write(output, &bytes) {
        eprintln!("error: cannot write {}: {}", output, e);
        return 1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(output, std::fs::Permissions::from_mode(0o755));
    }
    let goals = out.program.goals.len();
    let frozen = files.iter().filter(|(k, _)| k.starts_with("frozen/")).count();
    println!("built {} ({:.1} MB): {} source file(s), {} goal(s), {} frozen artifact(s) embedded", output, bytes.len() as f64 / 1_048_576.0, files.len() - frozen, goals, frozen);
    println!("it runs standalone and never calls a model unless IRIS_LIVE=1 is set");
    0
}

fn read_trailer(exe: &[u8]) -> Option<(usize, &[u8])> {
    if exe.len() < 16 || &exe[exe.len() - 8..] != BUNDLE_MAGIC {
        return None;
    }
    let len_bytes: [u8; 8] = exe[exe.len() - 16..exe.len() - 8].try_into().ok()?;
    let len = u64::from_le_bytes(len_bytes) as usize;
    let start = exe.len().checked_sub(16 + len)?;
    Some((start, &exe[start..exe.len() - 16]))
}

/// If this executable carries an embedded program, return it.
pub fn embedded_project() -> Option<Project> {
    let exe = std::fs::read(std::env::current_exe().ok()?).ok()?;
    let (_, payload) = read_trailer(&exe)?;
    bundle_project(std::str::from_utf8(payload).ok()?)
}

/// The project described by a bundle document (`{"entry": ..., "files": {...}}`).
pub fn bundle_project(text: &str) -> Option<Project> {
    let doc = Json::parse(text).ok()?;
    let entry = doc.get("entry")?.as_str()?.to_string();
    let mut files = HashMap::new();
    for (k, v) in doc.get("files")?.as_obj()? {
        files.insert(k.clone(), v.as_str()?.to_string());
    }
    Some(Project::from_bundle(files, entry))
}

/// Build a standalone executable whose functions are compiled to machine code
/// (`iris build --aot`): Core IR -> Rust -> `rustc`. Functions the translator
/// cannot handle stay interpreted inside the same executable.
#[cfg(not(target_arch = "wasm32"))]
pub fn cmd_build_aot(env: GoalEnv, output: &str, rust_target: Option<&str>) -> i32 {
    let started = std::time::Instant::now();
    let out = match prepare(&env, env.mode != FrozenMode::Frozen) {
        Ok(o) => o,
        Err(()) => return 1,
    };
    let (entry, files) = bundle_files(&env.project, &out);
    let doc = Json::obj(vec![
        ("entry", Json::str(entry.clone())),
        ("built", Json::str(goal::utc_timestamp())),
        ("iris", Json::str(env!("CARGO_PKG_VERSION"))),
        ("files", Json::Obj(files.iter().map(|(k, v)| (k.clone(), Json::str(v.clone()))).collect())),
    ]);
    let bundle_text = doc.dump();
    // Check the program again from the bundle: that is exactly what the
    // executable rebuilds at start-up, so ids and source positions agree.
    let Some(bundled) = bundle_project(&bundle_text) else {
        eprintln!("error: could not bundle the program");
        return 1;
    };
    let again = compile(&bundled, &HashMap::new(), &[]);
    if diag::has_errors(&again.diags) {
        print_errors(&again);
        eprintln!("error: the bundled program does not check (a file outside the project folder?)");
        return 1;
    }
    let fingerprint = crate::native::fingerprint(&again.program.sources);
    let generated = crate::aot::generate(&again.program, fingerprint);
    let name = crate::check::module_name_of(&env.project.entry);
    let root = if env.project.root.is_empty() { ".".to_string() } else { env.project.root.clone() };
    let work = std::path::PathBuf::from(format!("{}/.iris/aot/{}", root, name));
    if let Err(e) = std::fs::create_dir_all(&work) {
        eprintln!("error: cannot create {}: {}", work.display(), e);
        return 1;
    }
    let main_rs = work.join("main.rs");
    if let Err(e) = std::fs::write(&main_rs, &generated.source).and_then(|_| std::fs::write(work.join("bundle.json"), &bundle_text)) {
        eprintln!("error: cannot write the generated source to {}: {}", work.display(), e);
        return 1;
    }
    let rlib = match crate::aot::ensure_runtime(rust_target) {
        Ok(p) => p,
        Err(m) => {
            eprintln!("error: {}", m);
            return 1;
        }
    };
    if let Err(m) = crate::aot::compile_program(&main_rs, output, &rlib, rust_target) {
        eprintln!("error: {}", m);
        return 1;
    }
    let size = std::fs::metadata(output).map(|m| m.len()).unwrap_or(0);
    let frozen = files.iter().filter(|(k, _)| k.starts_with("frozen/")).count();
    println!(
        "built {} ({:.1} MB) in {:.1}s: {} of {} functions compiled to machine code, {} source file(s), {} frozen artifact(s) embedded",
        output,
        size as f64 / 1_048_576.0,
        started.elapsed().as_secs_f64(),
        generated.compiled,
        generated.total,
        files.len() - frozen,
        frozen
    );
    for (fname, why) in &generated.skipped {
        println!("  interpreted: {} ({})", fname, why);
    }
    println!("generated Rust: {}", main_rs.display());
    println!("it runs standalone and never calls a model unless IRIS_LIVE=1 is set");
    0
}

/// Run the program embedded in this executable.
pub fn run_embedded(project: Project, args: Vec<String>) -> i32 {
    let live = std::env::var("IRIS_LIVE").map(|v| v == "1").unwrap_or(false);
    let mode = if live { FrozenMode::Auto } else { FrozenMode::Frozen };
    let env = GoalEnv::new(project, mode, None, None);
    let out = compile(&env.project, &HashMap::new(), &[]);
    if diag::has_errors(&out.diags) {
        print_errors(&out);
        return 1;
    }
    let app_fns = pure_app(&out);
    // A built app accepts `--port N` and `--no-window` (serve only: for tests, kiosks, or a
    // phone on the same network pointing its browser at this machine).
    let app_port = args.iter().position(|a| a == "--port").and_then(|i| args.get(i + 1)).and_then(|p| p.parse::<u16>().ok()).unwrap_or(0);
    let app_window = !args.iter().any(|a| a == "--no-window");
    let it = new_interp(Arc::new(out.program), env, args);
    let outcome = interp::run_program(&it);
    if let (Some(fns), Outcome::Ok) = (app_fns, &outcome) {
        let code = crate::app::serve_app(&it, fns, app_port, app_window);
        crate::rtext::shutdown(&it);
        return code;
    }
    crate::rtext::shutdown(&it);
    finish_outcome(outcome)
}

// ------------------------------------------------------------- web target

const WEB_LOADER: &str = r#"
const dec = new TextDecoder(), enc = new TextEncoder();
let ex = null;
function callWasm(fn, text) {
  const data = enc.encode(text);
  const p = ex.iris_alloc(data.length);
  new Uint8Array(ex.memory.buffer, p, data.length).set(data);
  const rc = fn(p, data.length);
  ex.iris_free(p, data.length);
  return [rc, dec.decode(new Uint8Array(ex.memory.buffer, ex.iris_out_ptr(), ex.iris_out_len()))];
}
const irisReady = (async () => {
  const bytes = Uint8Array.from(atob(IRIS_WASM), (c) => c.charCodeAt(0));
  const imports = { env: {
    iris_host_now: () => Date.now(),
    iris_host_log: (p, n) => console.log(dec.decode(new Uint8Array(ex.memory.buffer, p, n))),
  } };
  const { instance } = await WebAssembly.instantiate(bytes, imports);
  ex = instance.exports;
  const [rc, html] = callWasm(ex.iris_start, JSON.stringify(IRIS_BUNDLE));
  const t = document.createElement('template');
  if (rc === 0) { t.innerHTML = html; } else { const pre = document.createElement('pre'); pre.style.cssText = 'color:#b00020;white-space:pre-wrap'; pre.textContent = html; t.content.appendChild(pre); }
  sync(document.getElementById('app'), t.content);
  document.documentElement.dataset.iris = rc === 0 ? 'ready' : 'error';
})();
const irisTransport = async (ev) => { await irisReady; return callWasm(ex.iris_event, JSON.stringify(ev))[1]; };
"#;

/// The Iris runtime compiled to WebAssembly (built separately; see build.sh / build.ps1).
fn find_web_runtime() -> Result<Vec<u8>, String> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("IRIS_WEB_RUNTIME") {
        candidates.push(p.into());
    }
    if let Ok(exe) = std::env::current_exe() {
        // The installers put `iris` on PATH through a link (/usr/bin/iris → /usr/lib/iris/iris), and on
        // macOS current_exe() is the link itself, so look beside the file it points to as well.
        let mut exes = vec![exe.clone()];
        if let Ok(real) = std::fs::canonicalize(&exe) {
            if real != exe {
                exes.push(real);
            }
        }
        for exe in exes {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("iris_web.wasm"));
                candidates.push(dir.join("../wasm32-unknown-unknown/release/iris_rt.wasm"));
            }
        }
    }
    for c in &candidates {
        if let Ok(bytes) = std::fs::read(c) {
            return Ok(bytes);
        }
    }
    Err("the WebAssembly runtime `iris_web.wasm` was not found next to the iris executable.\n  build it once with:  cargo rustc --lib --release --target wasm32-unknown-unknown --crate-type cdylib -- -C link-arg=-zstack-size=16777216\n  (build.sh / build.ps1 do this and copy it into place), or point IRIS_WEB_RUNTIME at the file".to_string())
}

/// `iris build --target web`: one self-contained HTML file. The page is
/// rendered at build time (instant first paint) and the embedded runtime
/// takes over in the browser — no server, no network, no dependencies.
pub fn cmd_build_web(env: GoalEnv, output: &str) -> i32 {
    let out = match prepare(&env, env.mode != FrozenMode::Frozen) {
        Ok(o) => o,
        Err(()) => return 1,
    };
    let runtime = match find_web_runtime() {
        Ok(b) => b,
        Err(m) => {
            eprintln!("error: {}", m);
            return 1;
        }
    };
    let (entry, files) = bundle_files(&env.project, &out);
    let fns = crate::app::find_app(&out);
    if let Ok(f) = &fns {
        // In the browser there is no file system, network, process or model access.
        let allowed = crate::types::FX_TIME | crate::types::FX_RAND;
        for (name, fid) in [("init", f.init), ("update", f.update), ("view", f.view)] {
            let extra = out.effects[fid as usize] & !allowed;
            if extra != 0 {
                eprintln!("error: `{}` uses `{}`, which is not available in a web page", name, crate::types::effects_show(extra));
                eprintln!("  the browser build runs with no file system, network, process or model access; keep that logic in a server or use `iris app` for a desktop app");
                return 1;
            }
        }
    }
    let default_title = crate::check::module_name_of(&env.project.entry);
    let it = new_interp(Arc::new(out.program), env, Vec::new());
    let _ = it.rt.capture();
    for init in it.prog.const_inits.clone() {
        let _ = it.call(init, Vec::new(), &[], Default::default());
    }
    let css = crate::app::ui_css(&it);
    let (title, body, kind) = match fns {
        Ok(f) => match crate::app::App::start(&it, f) {
            Ok(app) => (app.title(&it), app.render(&it), "app"),
            Err(e) => {
                eprint!("error: `init` failed while pre-rendering the page:\n{}", e);
                return 1;
            }
        },
        Err(_) => (default_title, "<p class=\"muted\">Running…</p>".to_string(), "program"),
    };
    let bundle = Json::obj(vec![("entry", Json::str(entry)), ("files", Json::Obj(files.iter().map(|(k, v)| (k.clone(), Json::str(v.clone()))).collect()))]).dump().replace("</", "<\\/");
    let transport = format!("const IRIS_WASM = \"{}\";\nconst IRIS_BUNDLE = {};\n{}", crate::net::base64_encode(&runtime), bundle, WEB_LOADER);
    let html = crate::app::shell_html(&title, &css, &body, &transport, "");
    if let Err(e) = std::fs::write(output, &html) {
        eprintln!("error: cannot write {}: {}", output, e);
        return 1;
    }
    println!("built {} ({:.1} MB): a self-contained {} — open it in any browser, no server needed", output, html.len() as f64 / 1_048_576.0, if kind == "app" { "web app" } else { "page that runs the program" });
    0
}

// ------------------------------------------------------------ wasm target

/// The top-level functions of the entry file: what `--target wasm` exports.
pub fn entry_functions(out: &CheckOutput) -> Vec<crate::ir::FnId> {
    out.sigs
        .iter()
        .enumerate()
        .filter(|(_, s)| s.def.is_some() && s.builtin.is_none() && s.module == out.entry_module && !s.is_root && !s.is_method && s.owner == crate::check::Owner::None && !out.impl_files.contains_key(&s.span.file))
        .map(|(fid, _)| fid as crate::ir::FnId)
        .collect()
}

/// `iris build --target wasm`: compile the entry file's functions ahead of time into one
/// WebAssembly module (`wasm_backend.rs`). A function the backend cannot compile yet is
/// reported with the reason and left out; nothing is approximated.
pub fn cmd_build_wasm(project: &Project, output: &str) -> i32 {
    let out = compile(project, &HashMap::new(), &[]);
    if !program_errors(&out).is_empty() {
        for d in program_errors(&out) {
            eprintln!("{}", diag::render_human(d, &out.program.sources));
        }
        return 1;
    }
    let built = crate::wasm_backend::compile(&out.program, &entry_functions(&out));
    for s in &built.skipped {
        let d = Diag::warning("W0901", s.span, format!("`{}` is not yet supported by the AOT backend: {}", s.name, s.reason))
            .help("it is left out of the module; `iris run` and the other build targets still run it");
        eprintln!("{}", diag::render_human(&d, &out.program.sources));
    }
    let exported: Vec<&crate::wasm_backend::Compiled> = built.functions.iter().filter(|f| f.exported).collect();
    if exported.is_empty() {
        eprintln!("error: nothing to build: no top-level function of {} can be compiled ahead of time yet", project.entry);
        eprintln!("  the AOT backend compiles functions over `int`, `float` and `bool` (see docs/ARCHITECTURE.md)");
        return 1;
    }
    if let Err(e) = std::fs::write(output, &built.wasm) {
        eprintln!("error: cannot write {}: {}", output, e);
        return 1;
    }
    println!("built {} ({} bytes): {} function(s) compiled ahead of time to WebAssembly", output, built.wasm.len(), built.functions.len());
    for f in &exported {
        println!("  export {}", f.signature);
    }
    let internal = built.functions.len() - exported.len();
    if internal > 0 {
        println!("  plus {} function(s) they call, not exported", internal);
    }
    if !built.skipped.is_empty() {
        println!("left out: {} function(s) not yet supported by the AOT backend (see the warnings)", built.skipped.len());
    }
    if out.program.entry_has_code {
        println!("note: top-level statements are not part of the module; it exports functions only");
    }
    0
}

// ---------------------------------------------------------------- corpus

/// Export run logs as chat-format JSONL for fine-tuning: every accepted
/// answer, and every (failed attempt + feedback -> next attempt) repair.
pub fn cmd_corpus(project: &Project, output: Option<&str>) -> i32 {
    let path = format!("{}/.iris/runs/attempts.jsonl", project.root);
    let Ok(text) = std::fs::read_to_string(&path) else {
        eprintln!("no run log found at {} — solve some goals first", path);
        return 1;
    };
    let mut lines_out = Vec::new();
    for line in text.lines() {
        let Ok(j) = Json::parse(line) else { continue };
        if j.get("met").and_then(|m| m.as_bool()) != Some(true) {
            continue;
        }
        let mut messages = vec![Json::obj(vec![("role", Json::str("system")), ("content", j.get("system").cloned().unwrap_or(Json::str("")))])];
        if let Some(ms) = j.get("messages").and_then(|m| m.as_arr()) {
            messages.extend(ms.iter().cloned());
        }
        messages.push(Json::obj(vec![("role", Json::str("assistant")), ("content", j.get("response").cloned().unwrap_or(Json::str("")))]));
        lines_out.push(Json::obj(vec![("messages", Json::Arr(messages))]).dump());
    }
    let body = lines_out.join("\n") + "\n";
    match output {
        Some(p) => {
            if let Err(e) = std::fs::write(p, &body) {
                eprintln!("error: cannot write {}: {}", p, e);
                return 1;
            }
            println!("wrote {} verified conversation(s) to {}", lines_out.len(), p);
        }
        None => print!("{}", body),
    }
    0
}
