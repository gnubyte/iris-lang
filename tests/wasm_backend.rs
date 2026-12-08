//! Tests of the ahead-of-time WebAssembly backend (`src/wasm_backend.rs`).
//!
//! The reference is the interpreter. A program is compiled to a module, the module is
//! decoded, validated and run by the independent test VM in `tests/wasm_vm`, and every
//! result — values and traps alike, down to the source line of a trap — is compared with
//! what the interpreter does for the same call:
//!
//!   * the numeric kernels in `tests/wasm_backend/kernels.iris`, with the calls listed in
//!     `tests/wasm_backend/browser.iris`;
//!   * every language form of the numeric core in `tests/wasm_backend/forms.iris`;
//!   * every operator on a grid of edge values, with variable and constant operands;
//!   * a few thousand randomly generated expressions and programs.
//!
//! With IRIS_TEST_BROWSER=1 (needs a local Edge or Chrome) a real engine joins in: every call
//! any of these tests makes into a compiled module is repeated in the browser and must do
//! there exactly what it did in the test VM, and `compiled_kernels_agree_in_a_browser` runs
//! the kernels from an Iris program, as a user would. Golden files (`tests/wasm_backend/*.out`,
//! `*.err`) are regenerated with IRIS_BLESS=1.

mod wasm_vm;

use iris_rt::ast::{BinOp, CmpOp};
use iris_rt::diag::{self, Span};
use iris_rt::driver::{self, Project};
use iris_rt::goal::{FrozenMode, GoalEnv};
use iris_rt::interp::{Interp, Unwind};
use iris_rt::ir::*;
use iris_rt::types::Type;
use iris_rt::value::Value;
use iris_rt::wasm_backend::{self, Output};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use wasm_vm::{Instance, Module, Trap, Val, VT};

// ------------------------------------------------------------------ harness

#[derive(Clone, Copy, Debug)]
enum Arg {
    I(i64),
    F(f64),
    B(bool),
}

/// What a call did, in terms both engines can be compared on.
#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    Int(i64),
    /// The bit pattern; all NaNs count as one value.
    Float(u64),
    Bool(bool),
    Unit,
    /// The kind of trap and the source line it was reported at (0 when there is none).
    Trap(&'static str, u32),
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Outcome::Int(v) => write!(f, "{}", v),
            Outcome::Float(bits) => write!(f, "{:?} (bits {:#018x})", f64::from_bits(*bits), bits),
            Outcome::Bool(v) => write!(f, "{}", v),
            Outcome::Unit => write!(f, "None"),
            Outcome::Trap(kind, line) => write!(f, "trap: {} (line {})", kind, line),
        }
    }
}

fn float_bits(v: f64) -> u64 {
    if v.is_nan() {
        f64::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

/// The interpreter's trap messages, by kind.
fn interp_trap_kind(msg: &str) -> &'static str {
    const KINDS: &[(&str, &str)] = &[
        ("integer overflow", "overflow"),
        ("division by zero", "division by zero"),
        ("modulo by zero", "modulo by zero"),
        ("negative exponent", "negative exponent"),
        ("shift amount", "shift"),
        ("cannot convert", "float to int"),
        ("cannot round", "float to int"),
        ("math.sqrt of a negative", "sqrt"),
        ("assertion failed", "assert"),
        ("range() step", "range step"),
    ];
    match KINDS.iter().find(|(needle, _)| msg.contains(needle)) {
        Some((_, kind)) => kind,
        None => panic!("the interpreter stopped with a trap these tests do not know: {}", msg),
    }
}

/// The module's trap codes, by the same kinds.
fn wasm_trap_kind(code: u32) -> &'static str {
    match code {
        wasm_backend::TRAP_OVERFLOW => "overflow",
        wasm_backend::TRAP_DIV_ZERO => "division by zero",
        wasm_backend::TRAP_MOD_ZERO => "modulo by zero",
        wasm_backend::TRAP_NEG_EXPONENT => "negative exponent",
        wasm_backend::TRAP_SHIFT => "shift",
        wasm_backend::TRAP_FLOAT_TO_INT => "float to int",
        wasm_backend::TRAP_SQRT => "sqrt",
        wasm_backend::TRAP_ASSERT => "assert",
        wasm_backend::TRAP_RANGE_STEP => "range step",
        other => panic!("the module recorded an unknown trap code {}", other),
    }
}

/// Calls compared so far by all tests of this process (`--nocapture` shows the tally).
static COMPARED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// One program in both engines.
struct Engines {
    prog: Arc<Program>,
    it: Interp,
    out: Output,
    vm: Instance,
    by_name: HashMap<String, FnId>,
    /// Every call made into the compiled module and what it did, as JavaScript source:
    /// `["name",[args],"outcome"]`. Replayed in a real engine by `check_in_browser`.
    log: Vec<String>,
}

/// An argument as a JavaScript literal (`int` is an i64, so a BigInt).
fn js_arg(a: &Arg) -> String {
    match a {
        Arg::I(v) => format!("{}n", v),
        Arg::B(v) => (*v as u8).to_string(),
        Arg::F(v) if v.is_nan() => "NaN".to_string(),
        Arg::F(v) if v.is_infinite() => (if *v > 0.0 { "Infinity" } else { "-Infinity" }).to_string(),
        Arg::F(v) => format!("{:?}", v),
    }
}

fn memory_project(source: &str) -> Project {
    let mut files = HashMap::new();
    files.insert("main.iris".to_string(), source.to_string());
    Project::from_bundle(files, "main.iris".to_string())
}

impl Engines {
    /// Compile `exports` of a Core IR program and load the result into the test VM.
    fn new(prog: Program, exports: &[FnId]) -> Engines {
        let out = wasm_backend::compile(&prog, exports);
        let module = match Module::load(&out.wasm) {
            Ok(m) => m,
            Err(e) => panic!("the backend emitted a module that does not validate: {}", e),
        };
        let prog = Arc::new(prog);
        let env = GoalEnv::new(memory_project(""), FrozenMode::Frozen, None, None);
        let it = driver::new_interp(prog.clone(), env, Vec::new());
        let mut vm = Instance::new(module);
        // Far more than any call in these tests needs; a loop that fails to end stops here.
        vm.step_limit = 200_000_000;
        let by_name = out.functions.iter().filter(|f| f.exported).map(|f| (f.name.clone(), f.fid)).collect();
        Engines { prog, it, out, vm, by_name, log: Vec::new() }
    }

    /// Check a source program and compile the top-level functions of its entry file.
    fn from_source(source: &str) -> Engines {
        let checked = driver::compile(&memory_project(source), &HashMap::new(), &[]);
        let errors: Vec<String> = checked.diags.iter().filter(|d| d.is_error()).map(|d| diag::render_human(d, &checked.program.sources)).collect();
        assert!(errors.is_empty(), "the test program has errors:\n{}", errors.join("\n"));
        let exports = driver::entry_functions(&checked);
        Engines::new(checked.program, &exports)
    }

    fn line(&self, span: Span) -> u32 {
        if span == Span::default() {
            return 0;
        }
        self.prog.sources.file(span.file).map(|f| f.line_col(span.lo).0 as u32).unwrap_or(0)
    }

    fn interp(&self, fid: FnId, args: &[Arg]) -> Outcome {
        let values: Vec<Value> = args
            .iter()
            .map(|a| match a {
                Arg::I(v) => Value::Int(*v),
                Arg::F(v) => Value::Float(*v),
                Arg::B(v) => Value::Bool(*v),
            })
            .collect();
        match self.it.call(fid, values, &[], Span::default()) {
            Ok((Value::Int(v), _)) => Outcome::Int(v),
            Ok((Value::Float(v), _)) => Outcome::Float(float_bits(v)),
            Ok((Value::Bool(v), _)) => Outcome::Bool(v),
            Ok((Value::None, _)) => Outcome::Unit,
            Ok((other, _)) => panic!("the interpreter returned {:?}", other),
            Err(Unwind::Trap(t)) => Outcome::Trap(interp_trap_kind(&t.msg), self.line(t.span)),
            Err(_) => panic!("the interpreter stopped without a trap"),
        }
    }

    fn wasm(&mut self, name: &str, args: &[Arg]) -> Outcome {
        let values: Vec<Val> = args
            .iter()
            .map(|a| match a {
                Arg::I(v) => Val::I64(*v),
                Arg::F(v) => Val::F64(*v),
                Arg::B(v) => Val::I32(*v as i32),
            })
            .collect();
        let global = |vm: &Instance, name: &str| match vm.global(name) {
            Some(Val::I32(v)) => v as u32,
            other => panic!("the module must export the i32 global `{}`, found {:?}", name, other),
        };
        let (outcome, seen) = match self.vm.call(name, &values) {
            Ok(Some(Val::I64(v))) => (Outcome::Int(v), format!("i:{}", v)),
            Ok(Some(Val::F64(v))) if v.is_nan() => (Outcome::Float(float_bits(v)), "f:nan".to_string()),
            Ok(Some(Val::F64(v))) => (Outcome::Float(float_bits(v)), format!("f:{:x}", v.to_bits())),
            Ok(Some(Val::I32(v))) => {
                assert!(v == 0 || v == 1, "`{}` returned the bool {}", name, v);
                (Outcome::Bool(v == 1), format!("b:{}", v))
            }
            Ok(None) => (Outcome::Unit, "u".to_string()),
            Err(Trap::Unreachable) => {
                let code = global(&self.vm, wasm_backend::TRAP_GLOBAL);
                let line = global(&self.vm, wasm_backend::TRAP_LINE_GLOBAL);
                assert!(code != 0, "`{}` executed `unreachable` without recording a trap", name);
                (Outcome::Trap(wasm_trap_kind(code), line), format!("t:{}:{}", code, line))
            }
            // Every Iris trap is checked for explicitly; a raw trap means a check is missing.
            Err(other) => panic!("`{}{:?}` hit a raw WebAssembly trap: {:?}", name, args, other),
        };
        self.vm.reset_globals();
        let js_args: Vec<String> = args.iter().map(js_arg).collect();
        self.log.push(format!("[\"{}\",[{}],\"{}\"]", name, js_args.join(","), seen));
        outcome
    }

    /// Run a call in both engines and insist on the same outcome.
    fn agree(&mut self, name: &str, args: &[Arg]) -> Outcome {
        let fid = match self.by_name.get(name) {
            Some(fid) => *fid,
            None => panic!("`{}` was not compiled: {}", name, self.why_skipped(name)),
        };
        let expected = self.interp(fid, args);
        let got = self.wasm(name, args);
        COMPARED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if expected != got {
            let f = &self.prog.fns[fid as usize];
            panic!("`{}{:?}`\n  interpreter:     {}\n  compiled module: {}\n  body: {:?}", name, args, expected, got, f.body);
        }
        expected
    }

    fn why_skipped(&self, name: &str) -> String {
        self.out.skipped.iter().find(|s| s.name == name).map(|s| s.reason.clone()).unwrap_or_else(|| "it is not among the exports".to_string())
    }

    fn assert_all_compiled(&self) {
        let skipped: Vec<String> = self.out.skipped.iter().map(|s| format!("{}: {}", s.name, s.reason)).collect();
        assert!(skipped.is_empty(), "these functions were expected to compile:\n{}", skipped.join("\n"));
    }
}

thread_local! {
    /// One headless page per test thread, opened on first use.
    static PAGE: std::cell::RefCell<Option<iris_rt::browser::Session>> = const { std::cell::RefCell::new(None) };
}

/// Runs a list of logged calls against `window.x` (the module's exports) and reports the
/// ones whose outcome differs. Outcomes are spelled as the test VM spells them: `i:<int>`,
/// `f:<bits in hex>` or `f:nan`, `b:<0|1>`, `u` for no result, `t:<trap code>:<line>`.
const REPLAY_JS: &str = "
  const x = window.x, buf = new Float64Array(1), bits = new BigUint64Array(buf.buffer), bad = [];
  for (const [name, args, want] of calls) {
    x.iris_trap.value = 0;
    x.iris_trap_line.value = 0;
    let got;
    try {
      const r = x[name](...args);
      if (r === undefined) got = 'u';
      else if (typeof r === 'bigint') got = 'i:' + r;
      else if (want[0] === 'b') got = 'b:' + r;
      else if (Number.isNaN(r)) got = 'f:nan';
      else { buf[0] = r; got = 'f:' + bits[0].toString(16); }
    } catch (e) {
      got = (e instanceof WebAssembly.RuntimeError ? 't:' : e.constructor.name + ':') + x.iris_trap.value + ':' + x.iris_trap_line.value;
    }
    if (got !== want && bad.length < 8) bad.push(name + '(' + args.join(', ') + ') gave ' + got + ' in the browser, ' + want + ' in the test VM');
  }
  return { checked: calls.length, bad };
";

impl Engines {
    /// With IRIS_TEST_BROWSER set: repeat every call made into the compiled module so far in a
    /// real engine, and insist that it does there exactly what it did in the test VM. This
    /// keeps the test VM itself honest. Without the variable it does nothing.
    fn check_in_browser(&mut self) {
        println!("compared so far, compiled module against interpreter: {} calls", COMPARED.load(std::sync::atomic::Ordering::Relaxed));
        if std::env::var("IRIS_TEST_BROWSER").is_err() || self.log.is_empty() {
            return;
        }
        let load = format!(
            "(async () => {{ const bytes = Uint8Array.from(atob('{}'), (c) => c.charCodeAt(0)); window.x = (await WebAssembly.instantiate(bytes)).instance.exports; return Object.keys(window.x).length; }})()",
            iris_rt::net::base64_encode(&self.out.wasm)
        );
        let log = std::mem::take(&mut self.log);
        PAGE.with(|cell| {
            let mut page = cell.borrow_mut();
            if page.is_none() {
                *page = Some(iris_rt::browser::Session::open("data:text/html,<title>iris aot tests</title>", true).unwrap_or_else(|e| panic!("cannot open a browser: {}", e)));
            }
            let browser = &mut page.as_mut().unwrap().browser;
            if let Err(e) = browser.eval(&load) {
                panic!("the browser rejected a module the test VM accepted: {}", e);
            }
            for chunk in log.chunks(4000) {
                let script = format!("(() => {{ const calls = [{}];{} }})()", chunk.join(","), REPLAY_JS);
                let reply = browser.eval(&script).unwrap_or_else(|e| panic!("the replay script failed: {}", e));
                let checked = reply.get("checked").and_then(|n| n.as_i64()).unwrap_or(-1);
                let bad: Vec<String> = reply.get("bad").and_then(|b| b.as_arr()).map(|items| items.iter().filter_map(|j| j.as_str().map(str::to_string)).collect()).unwrap_or_default();
                assert!(checked == chunk.len() as i64 && bad.is_empty(), "the browser disagrees with the test VM ({} of {} calls replayed):\n{}", checked, chunk.len(), bad.join("\n"));
            }
        });
    }
}

/// The interpreter recurses on the native stack, so the tests run on a roomy thread.
fn on_big_stack(f: impl FnOnce() + Send + 'static) {
    let handle = std::thread::Builder::new().stack_size(1 << 30).spawn(f).expect("cannot start the test thread");
    if let Err(panic) = handle.join() {
        std::panic::resume_unwind(panic);
    }
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("cannot read {}: {}", rel, e)).replace("\r\n", "\n")
}

/// `fib(24)`, `clamp(nan, 0.0, 1.0)`, `logic(True, False, 3)` -> name and arguments.
fn parse_call(call: &str) -> (String, Vec<Arg>) {
    let open = call.find('(').unwrap_or_else(|| panic!("not a call: {}", call));
    let inner = call[open + 1..].strip_suffix(')').unwrap_or_else(|| panic!("not a call: {}", call));
    let args = inner
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s {
            "True" => Arg::B(true),
            "False" => Arg::B(false),
            "nan" => Arg::F(f64::NAN),
            "inf" => Arg::F(f64::INFINITY),
            "-inf" => Arg::F(f64::NEG_INFINITY),
            s if s.contains('.') || s.contains('e') => Arg::F(s.parse().unwrap_or_else(|_| panic!("bad float `{}` in {}", s, call))),
            s => Arg::I(s.parse().unwrap_or_else(|_| panic!("bad int `{}` in {}", s, call))),
        })
        .collect();
    (call[..open].to_string(), args)
}

/// The calls of `tests/wasm_backend/browser.iris`: (kind of check, call text, expected trap message).
fn kernel_cases() -> Vec<(String, String, String)> {
    let mut cases = Vec::new();
    for line in read("tests/wasm_backend/browser.iris").lines() {
        let Some(at) = line.find("r.append(check_") else { continue };
        let rest = &line[at + "r.append(check_".len()..];
        let kind = rest[..rest.find('(').unwrap()].to_string();
        let quoted: Vec<&str> = rest.split('"').collect();
        assert!(quoted.len() >= 3, "no quoted call in: {}", line);
        let why = if kind == "trap" { quoted[3].to_string() } else { String::new() };
        cases.push((kind, quoted[1].to_string(), why));
    }
    assert!(cases.len() > 100, "tests/wasm_backend/browser.iris lists only {} calls", cases.len());
    cases
}

// ------------------------------------------------------------------ kernels

#[test]
fn kernels_agree_with_the_interpreter() {
    on_big_stack(|| {
        let mut e = Engines::from_source(&read("tests/wasm_backend/kernels.iris"));
        // `main` prints; everything else is in the module.
        let skipped: Vec<&str> = e.out.skipped.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(skipped, ["main"]);
        assert!(e.out.skipped[0].reason.contains("`print`"), "{}", e.out.skipped[0].reason);
        for (kind, call, why) in kernel_cases() {
            let (name, args) = parse_call(&call);
            let outcome = e.agree(&name, &args);
            match (kind.as_str(), &outcome) {
                ("int", Outcome::Int(_)) | ("float", Outcome::Float(_)) | ("bool", Outcome::Bool(_)) | ("none", Outcome::Unit) => {}
                ("trap", Outcome::Trap(trap, line)) => {
                    let code = [1u32, 2, 3, 4, 5, 6, 7, 8, 9].into_iter().find(|c| wasm_backend::trap_message(*c) == why).unwrap_or_else(|| panic!("`{}` is not a trap message", why));
                    assert_eq!(*trap, wasm_trap_kind(code), "{}", call);
                    assert!(*line > 0, "{}: the trap has no source line", call);
                }
                _ => panic!("{} is listed as check_{} but gave {}", call, kind, outcome),
            }
        }
        e.check_in_browser();
    });
}

/// Every language form of the numeric core in `tests/wasm_backend/forms.iris`, as the checker
/// elaborates it, on a grid of arguments chosen from each function's signature.
#[test]
fn language_forms_agree_with_the_interpreter() {
    on_big_stack(|| {
        let mut e = Engines::from_source(&read("tests/wasm_backend/forms.iris"));
        e.assert_all_compiled();
        let edge_ints: &[i64] = &[0, 1, -1, 2, -2, 3, 7, -7, 10, 63, 64, 100, 1 << 31, (1 << 32) + 1, i64::MAX, i64::MIN, i64::MAX - 1, i64::MIN + 1];
        let small_ints: &[i64] = &[0, 1, 2, 3, 4, 5, 8, 13, -1, -4];
        let floats: &[f64] = &[0.0, -0.0, 1.0, -1.5, 2.5, 0.1, 7.0, 1e10, -1e300, 9.3e18, f64::INFINITY, f64::NEG_INFINITY, f64::NAN];
        let names = e.vm.module().function_exports();
        assert!(names.len() > 80, "only {} functions in forms.iris", names.len());
        let (mut calls, mut traps) = (0, 0);
        for name in &names {
            let (params, _) = e.vm.module().signature(name).unwrap();
            let ints = if name.starts_with("loop_") { small_ints } else { edge_ints };
            let pools: Vec<Vec<Arg>> = params
                .iter()
                .map(|t| match t {
                    VT::I64 => ints.iter().map(|v| Arg::I(*v)).collect(),
                    VT::F64 => floats.iter().map(|v| Arg::F(*v)).collect(),
                    VT::I32 => vec![Arg::B(false), Arg::B(true)],
                })
                .collect();
            // Every combination, counted like an odometer.
            let mut index = vec![0usize; pools.len()];
            loop {
                let args: Vec<Arg> = index.iter().zip(&pools).map(|(i, pool)| pool[*i]).collect();
                traps += matches!(e.agree(name, &args), Outcome::Trap(..)) as usize;
                calls += 1;
                let mut k = 0;
                while k < index.len() {
                    index[k] += 1;
                    if index[k] < pools[k].len() {
                        break;
                    }
                    index[k] = 0;
                    k += 1;
                }
                if k == index.len() {
                    break;
                }
            }
        }
        println!("language forms: {} functions, {} calls compared, {} of them traps", names.len(), calls, traps);
        assert!(calls > 20000 && traps > 1000 && calls - traps > 10000, "{} calls, {} traps", calls, traps);
        e.check_in_browser();
    });
}

/// Recursion is bounded by the engine's stack, not by the interpreter's fixed call limit:
/// the one documented difference between the two.
#[test]
fn deep_recursion_runs() {
    on_big_stack(|| {
        let mut e = Engines::from_source("def depth(n: int) -> int:\n    if n == 0:\n        return 0\n    return depth(n - 1) + 1\n");
        assert_eq!(e.agree("depth", &[Arg::I(1000)]), Outcome::Int(1000));
        assert_eq!(e.wasm("depth", &[Arg::I(10_000)]), Outcome::Int(10_000));
        e.check_in_browser();
    });
}

// ----------------------------------------------------------- Core IR by hand

fn param(name: &str, ty: Type) -> ParamInfo {
    ParamInfo { name: name.to_string(), ty, is_mut: false }
}

fn function(name: String, params: Vec<ParamInfo>, ret: Type, nslots: u32, body: Vec<CStmt>) -> Function {
    Function { name, params, ret, nslots, body, ..Function::default() }
}

fn engines_for(fns: Vec<Function>) -> Engines {
    let exports: Vec<FnId> = (0..fns.len() as FnId).collect();
    let e = Engines::new(Program { fns, ..Program::default() }, &exports);
    e.assert_all_compiled();
    e
}

fn local(slot: u32) -> CExpr {
    CExpr::Local(slot)
}
fn int(v: i64) -> CExpr {
    CExpr::Const(Value::Int(v))
}
fn float(v: f64) -> CExpr {
    CExpr::Const(Value::Float(v))
}
fn boolean(v: bool) -> CExpr {
    CExpr::Const(Value::Bool(v))
}
fn bin(op: BinOp, a: CExpr, b: CExpr) -> CExpr {
    CExpr::Bin(op, Box::new(a), Box::new(b), Span::default())
}
fn cmp(op: CmpOp, a: CExpr, b: CExpr) -> CExpr {
    CExpr::Cmp(op, Box::new(a), Box::new(b))
}
fn builtin(b: B, args: Vec<CExpr>) -> CExpr {
    CExpr::CallBuiltin(b, args, Span::default())
}
fn ret(e: CExpr) -> Vec<CStmt> {
    vec![CStmt::Return(Some(e))]
}

const INT_OPS: &[(BinOp, &str)] = &[
    (BinOp::Add, "add"),
    (BinOp::Sub, "sub"),
    (BinOp::Mul, "mul"),
    (BinOp::FloorDiv, "floordiv"),
    (BinOp::Mod, "mod"),
    (BinOp::Pow, "pow"),
    (BinOp::Shl, "shl"),
    (BinOp::Shr, "shr"),
    (BinOp::BitAnd, "and"),
    (BinOp::BitOr, "or"),
    (BinOp::BitXor, "xor"),
];

const CMP_OPS: &[(CmpOp, &str)] = &[(CmpOp::Eq, "eq"), (CmpOp::Ne, "ne"), (CmpOp::Lt, "lt"), (CmpOp::Le, "le"), (CmpOp::Gt, "gt"), (CmpOp::Ge, "ge")];

/// Where integer arithmetic changes behaviour: zero, signs, powers of two, the 32-bit
/// boundary (the fast path of multiplication), square roots and fractions of the 64-bit range.
const INTS: &[i64] = &[
    0,
    1,
    -1,
    2,
    -2,
    3,
    -3,
    5,
    -5,
    7,
    -7,
    10,
    -10,
    31,
    32,
    62,
    63,
    64,
    65,
    100,
    -100,
    255,
    1000,
    -1000,
    46340,
    46341,
    65536,
    2147483647,
    2147483648,
    -2147483648,
    -2147483649,
    3037000499,
    3037000500,
    -3037000499,
    -3037000500,
    4294967295,
    4294967296,
    4294967297,
    1 << 40,
    -(1 << 40),
    1 << 62,
    -(1 << 62),
    (1 << 62) + 1,
    i64::MAX / 2,
    i64::MAX / 2 + 1,
    i64::MIN / 2,
    i64::MIN / 2 - 1,
    i64::MAX / 3,
    i64::MAX / 3 + 1,
    i64::MIN / 3,
    i64::MIN / 3 - 1,
    i64::MAX,
    i64::MAX - 1,
    i64::MAX - 2,
    i64::MIN,
    i64::MIN + 1,
    i64::MIN + 2,
];

/// Signed zeros, halves (rounding ties), the edge of the int range, subnormals, infinities, NaN.
const FLOATS: &[f64] = &[
    0.0,
    -0.0,
    1.0,
    -1.0,
    0.5,
    -0.5,
    1.5,
    -1.5,
    2.5,
    -2.5,
    3.5,
    0.1,
    -0.1,
    2.0,
    3.0,
    7.0,
    -7.0,
    0.49999999999999994,
    123456.789,
    -123456.789,
    2147483647.5,
    4503599627370496.5,
    9007199254740992.0,
    9007199254740993.0,
    1e15,
    1e16,
    9.1e18,
    9.2e18,
    9.199999999999999e18,
    9.3e18,
    -9.1e18,
    -9.2e18,
    -9.3e18,
    9223372036854775807.0,
    -9223372036854775808.0,
    1e19,
    -1e19,
    1e-300,
    -1e-300,
    5e-324,
    1e300,
    -1e300,
    f64::MAX,
    f64::MIN,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NAN,
];

/// `x op y`, `x op C` and `C op x` for every integer operator and every pair of edge values:
/// the checked arithmetic, the constant specialisations and the runtime helpers, all against
/// the interpreter.
#[test]
fn integer_operators_agree_on_edge_values() {
    on_big_stack(|| {
        let ty = || Type::Int;
        let mut fns = Vec::new();
        for (op, name) in INT_OPS {
            fns.push(function(name.to_string(), vec![param("x", ty()), param("y", ty())], ty(), 2, ret(bin(*op, local(0), local(1)))));
            for (k, c) in INTS.iter().enumerate() {
                fns.push(function(format!("{}_c{}", name, k), vec![param("x", ty())], ty(), 1, ret(bin(*op, local(0), int(*c)))));
                fns.push(function(format!("c{}_{}", k, name), vec![param("x", ty())], ty(), 1, ret(bin(*op, int(*c), local(0)))));
            }
        }
        let mut e = engines_for(fns);
        let mut traps = 0;
        let mut calls = 0;
        for (_, name) in INT_OPS {
            for (k, x) in INTS.iter().enumerate() {
                for y in INTS {
                    let general = e.agree(name, &[Arg::I(*x), Arg::I(*y)]);
                    // The specialised forms must give what the general form gives.
                    assert_eq!(e.agree(&format!("c{}_{}", k, name), &[Arg::I(*y)]), general, "{} {} {}", x, name, y);
                    traps += matches!(general, Outcome::Trap(..)) as usize;
                    calls += 2;
                }
                for y in INTS {
                    let general = e.agree(name, &[Arg::I(*y), Arg::I(*x)]);
                    assert_eq!(e.agree(&format!("{}_c{}", name, k), &[Arg::I(*y)]), general, "{} {} {}", y, name, x);
                    calls += 2;
                }
            }
        }
        e.check_in_browser();
        // Both constants: nothing is left to evaluate but the check itself.
        let few: Vec<i64> = vec![0, 1, -1, 2, -3, 7, 63, 64, 3037000500, i64::MAX, i64::MIN, i64::MIN + 1];
        let mut fns = Vec::new();
        for (op, name) in INT_OPS {
            fns.push(function(name.to_string(), vec![param("x", ty()), param("y", ty())], ty(), 2, ret(bin(*op, local(0), local(1)))));
            for (i, a) in few.iter().enumerate() {
                for (j, b) in few.iter().enumerate() {
                    fns.push(function(format!("{}_{}_{}", name, i, j), Vec::new(), ty(), 0, ret(bin(*op, int(*a), int(*b)))));
                }
            }
        }
        let mut e = engines_for(fns);
        for (_, name) in INT_OPS {
            for (i, a) in few.iter().enumerate() {
                for (j, b) in few.iter().enumerate() {
                    let general = e.agree(name, &[Arg::I(*a), Arg::I(*b)]);
                    assert_eq!(e.agree(&format!("{}_{}_{}", name, i, j), &[]), general, "{} {} {}", a, name, b);
                    calls += 2;
                }
            }
        }
        e.check_in_browser();
        // The grid is only worth something if it reaches both outcomes often.
        println!("integer operators: {} calls compared, {} of them traps", calls, traps);
        assert!(traps > 5000 && calls - traps > 50000, "{} calls, {} traps", calls, traps);
    });
}

#[test]
fn integer_functions_and_comparisons_agree_on_edge_values() {
    on_big_stack(|| {
        let ty = || Type::Int;
        let one = || vec![param("x", ty())];
        let two = || vec![param("x", ty()), param("y", ty())];
        let list = |items: Vec<CExpr>| vec![CExpr::List(items)];
        let mut unary = vec![
            function("neg".into(), one(), ty(), 1, ret(CExpr::Neg(Box::new(local(0)), Span::default()))),
            function("invert".into(), one(), ty(), 1, ret(CExpr::Invert(Box::new(local(0))))),
            function("abs".into(), one(), ty(), 1, ret(builtin(B::Abs, vec![local(0)]))),
            function("truthy".into(), one(), Type::Bool, 1, ret(CExpr::Truthy(Box::new(local(0))))),
            function("to_float".into(), one(), Type::Float, 1, ret(CExpr::ToFloat(Box::new(local(0))))),
            // A computed operand goes through a temporary.
            function("neg_sum".into(), one(), ty(), 1, ret(CExpr::Neg(Box::new(bin(BinOp::Sub, local(0), int(1))), Span::default()))),
            function("abs_sum".into(), one(), ty(), 1, ret(builtin(B::Abs, vec![bin(BinOp::Sub, local(0), int(1))]))),
        ];
        let unary_names: Vec<String> = unary.iter().map(|f| f.name.clone()).collect();
        let mut binary = vec![
            function("min".into(), two(), ty(), 2, ret(builtin(B::MinOf, list(vec![local(0), local(1)])))),
            function("max".into(), two(), ty(), 2, ret(builtin(B::MaxOf, list(vec![local(0), local(1)])))),
            function("min3".into(), two(), ty(), 2, ret(builtin(B::MinOf, list(vec![local(0), int(7), local(1)])))),
            function("max3".into(), two(), ty(), 2, ret(builtin(B::MaxOf, list(vec![int(-7), local(0), local(1)])))),
            function("gcd".into(), two(), ty(), 2, ret(builtin(B::MathGcd, vec![local(0), local(1)]))),
        ];
        for (op, name) in CMP_OPS {
            binary.push(function(name.to_string(), two(), Type::Bool, 2, ret(cmp(*op, local(0), local(1)))));
        }
        let binary_names: Vec<String> = binary.iter().map(|f| f.name.clone()).collect();
        unary.append(&mut binary);
        let mut e = engines_for(unary);
        for x in INTS {
            for name in &unary_names {
                e.agree(name, &[Arg::I(*x)]);
            }
            for y in INTS {
                for name in &binary_names {
                    e.agree(name, &[Arg::I(*x), Arg::I(*y)]);
                }
            }
        }
        e.check_in_browser();
    });
}

#[test]
fn float_operators_agree_on_edge_values() {
    on_big_stack(|| {
        let ty = || Type::Float;
        let two = || vec![param("x", ty()), param("y", ty())];
        let ops: &[(BinOp, &str)] = &[(BinOp::Add, "add"), (BinOp::Sub, "sub"), (BinOp::Mul, "mul"), (BinOp::Div, "div"), (BinOp::FloorDiv, "floordiv"), (BinOp::Mod, "mod")];
        let consts: &[f64] = &[0.0, -0.0, 1.0, -1.5, 2.0, 1e300, 5e-324, f64::INFINITY, f64::NAN];
        let mut fns = Vec::new();
        let mut names = Vec::new();
        for (op, name) in ops {
            fns.push(function(name.to_string(), two(), ty(), 2, ret(bin(*op, local(0), local(1)))));
            // Computed operands: the divisor is checked without being evaluated twice.
            fns.push(function(format!("{}_computed", name), two(), ty(), 2, ret(bin(*op, bin(BinOp::Add, local(0), float(0.5)), bin(BinOp::Sub, local(1), float(0.5))))));
            names.push((name.to_string(), format!("{}_computed", name)));
            for (k, c) in consts.iter().enumerate() {
                fns.push(function(format!("{}_c{}", name, k), vec![param("x", ty())], ty(), 1, ret(bin(*op, local(0), float(*c)))));
                fns.push(function(format!("c{}_{}", k, name), vec![param("x", ty())], ty(), 1, ret(bin(*op, float(*c), local(0)))));
            }
        }
        for (op, name) in CMP_OPS {
            fns.push(function(name.to_string(), two(), Type::Bool, 2, ret(cmp(*op, local(0), local(1)))));
            fns.push(function(format!("{}_computed", name), two(), Type::Bool, 2, ret(cmp(*op, bin(BinOp::Mul, local(0), float(1.0)), bin(BinOp::Mul, local(1), float(1.0))))));
            names.push((name.to_string(), format!("{}_computed", name)));
            for (k, c) in consts.iter().enumerate() {
                fns.push(function(format!("{}_c{}", name, k), vec![param("x", ty())], Type::Bool, 1, ret(cmp(*op, local(0), float(*c)))));
                fns.push(function(format!("c{}_{}", k, name), vec![param("x", ty())], Type::Bool, 1, ret(cmp(*op, float(*c), local(0)))));
            }
        }
        let mut e = engines_for(fns);
        for x in FLOATS {
            for y in FLOATS {
                for (plain, computed) in &names {
                    e.agree(plain, &[Arg::F(*x), Arg::F(*y)]);
                    e.agree(computed, &[Arg::F(*x), Arg::F(*y)]);
                }
            }
            for (plain, _) in &names {
                for (k, c) in consts.iter().enumerate() {
                    let right = e.agree(&format!("{}_c{}", plain, k), &[Arg::F(*x)]);
                    assert_eq!(right, e.agree(plain, &[Arg::F(*x), Arg::F(*c)]), "{} {} {}", x, plain, c);
                    let left = e.agree(&format!("c{}_{}", k, plain), &[Arg::F(*x)]);
                    assert_eq!(left, e.agree(plain, &[Arg::F(*c), Arg::F(*x)]), "{} {} {}", c, plain, x);
                }
            }
        }
        // NaN equals NaN in Iris, unlike IEEE comparison: make sure that is what was tested.
        assert_eq!(e.agree("eq", &[Arg::F(f64::NAN), Arg::F(f64::NAN)]), Outcome::Bool(true));
        assert_eq!(e.agree("ne", &[Arg::F(f64::NAN), Arg::F(f64::NAN)]), Outcome::Bool(false));
        assert_eq!(e.agree("le", &[Arg::F(f64::NAN), Arg::F(f64::NAN)]), Outcome::Bool(false));
        assert_eq!(e.agree("eq", &[Arg::F(0.0), Arg::F(-0.0)]), Outcome::Bool(true));
        e.check_in_browser();
    });
}

#[test]
fn float_functions_and_conversions_agree_on_edge_values() {
    on_big_stack(|| {
        let ty = || Type::Float;
        let one = || vec![param("x", ty())];
        let two = || vec![param("x", ty()), param("y", ty())];
        let list = |items: Vec<CExpr>| vec![CExpr::List(items)];
        let mut fns = vec![
            function("neg".into(), one(), ty(), 1, ret(CExpr::Neg(Box::new(local(0)), Span::default()))),
            function("abs".into(), one(), ty(), 1, ret(builtin(B::Abs, vec![local(0)]))),
            function("fabs".into(), one(), ty(), 1, ret(builtin(B::MathFabs, vec![local(0)]))),
            function("sqrt".into(), one(), ty(), 1, ret(builtin(B::MathSqrt, vec![local(0)]))),
            function("isnan".into(), one(), Type::Bool, 1, ret(builtin(B::MathIsnan, vec![local(0)]))),
            function("isinf".into(), one(), Type::Bool, 1, ret(builtin(B::MathIsinf, vec![local(0)]))),
            function("truthy".into(), one(), Type::Bool, 1, ret(CExpr::Truthy(Box::new(local(0))))),
        ];
        for (b, name) in [(B::FloatToInt, "int"), (B::Round, "round"), (B::MathFloor, "floor"), (B::MathCeil, "ceil"), (B::MathTrunc, "trunc")] {
            fns.push(function(name.into(), one(), Type::Int, 1, ret(builtin(b, vec![local(0)]))));
        }
        let unary_names: Vec<String> = fns.iter().map(|f| f.name.clone()).collect();
        let binary = vec![
            function("min".into(), two(), ty(), 2, ret(builtin(B::MinOf, list(vec![local(0), local(1)])))),
            function("max".into(), two(), ty(), 2, ret(builtin(B::MaxOf, list(vec![local(0), local(1)])))),
            function("min3".into(), two(), ty(), 2, ret(builtin(B::MinOf, list(vec![local(0), float(0.0), local(1)])))),
            function("max3".into(), two(), ty(), 2, ret(builtin(B::MaxOf, list(vec![float(-0.0), local(0), local(1)])))),
        ];
        let binary_names: Vec<String> = binary.iter().map(|f| f.name.clone()).collect();
        fns.extend(binary);
        let mut e = engines_for(fns);
        let mut traps = 0;
        for x in FLOATS {
            for name in &unary_names {
                traps += matches!(e.agree(name, &[Arg::F(*x)]), Outcome::Trap(..)) as usize;
            }
            for y in FLOATS {
                for name in &binary_names {
                    e.agree(name, &[Arg::F(*x), Arg::F(*y)]);
                }
            }
        }
        println!("float functions: {} traps among {} values", traps, FLOATS.len());
        assert!(traps > 40, "only {} traps: the conversions were not pushed out of range", traps);
        // Ties round to even; the first of two equal values wins in min and max.
        assert_eq!(e.agree("round", &[Arg::F(2.5)]), Outcome::Int(2));
        assert_eq!(e.agree("round", &[Arg::F(3.5)]), Outcome::Int(4));
        assert_eq!(e.agree("round", &[Arg::F(-0.5)]), Outcome::Int(0));
        assert_eq!(e.agree("min", &[Arg::F(0.0), Arg::F(-0.0)]), Outcome::Float(0.0f64.to_bits()));
        assert_eq!(e.agree("max", &[Arg::F(-0.0), Arg::F(0.0)]), Outcome::Float((-0.0f64).to_bits()));
        assert_eq!(e.agree("int", &[Arg::F(9.3e18)]), Outcome::Trap("float to int", 0));
        e.check_in_browser();
    });
}

#[test]
fn bool_operators_agree() {
    on_big_stack(|| {
        let two = || vec![param("p", Type::Bool), param("q", Type::Bool)];
        let b = |e: CExpr| Box::new(e);
        let mut fns = vec![
            function("and".into(), two(), Type::Bool, 2, ret(CExpr::And(b(local(0)), b(local(1))))),
            function("or".into(), two(), Type::Bool, 2, ret(CExpr::Or(b(local(0)), b(local(1))))),
            function("not".into(), two(), Type::Bool, 2, ret(CExpr::Not(b(local(0))))),
            function("eq".into(), two(), Type::Bool, 2, ret(cmp(CmpOp::Eq, local(0), local(1)))),
            function("ne".into(), two(), Type::Bool, 2, ret(cmp(CmpOp::Ne, local(0), local(1)))),
            function("is".into(), two(), Type::Bool, 2, ret(cmp(CmpOp::Is, local(0), local(1)))),
            function("is_not".into(), two(), Type::Bool, 2, ret(cmp(CmpOp::IsNot, local(0), boolean(true)))),
            function("pick".into(), two(), Type::Int, 2, ret(CExpr::IfExp(b(local(0)), b(int(10)), b(CExpr::IfExp(b(local(1)), b(int(20)), b(int(30))))))),
            function("to_int".into(), two(), Type::Int, 2, ret(bin(BinOp::Add, builtin(B::BoolToInt, vec![local(0)]), bin(BinOp::Mul, int(2), builtin(B::BoolToInt, vec![local(1)]))))),
            function("truthy".into(), two(), Type::Bool, 2, ret(CExpr::Truthy(b(local(1))))),
        ];
        for (op, name) in [(BinOp::BitAnd, "bit_and"), (BinOp::BitOr, "bit_or"), (BinOp::BitXor, "bit_xor")] {
            fns.push(function(name.into(), two(), Type::Bool, 2, ret(bin(op, local(0), local(1)))));
            fns.push(function(format!("{}_const", name), two(), Type::Bool, 2, ret(bin(op, boolean(true), local(1)))));
        }
        // `and` / `or` must not evaluate their right side when the left decides: the right
        // side here traps.
        let trap = || cmp(CmpOp::Eq, bin(BinOp::FloorDiv, int(1), int(0)), int(0));
        fns.push(function("and_short".into(), two(), Type::Bool, 2, ret(CExpr::And(b(local(0)), b(trap())))));
        fns.push(function("or_short".into(), two(), Type::Bool, 2, ret(CExpr::Or(b(local(0)), b(trap())))));
        fns.push(function("pick_short".into(), two(), Type::Bool, 2, ret(CExpr::IfExp(b(local(0)), b(local(1)), b(trap())))));
        let names: Vec<String> = fns.iter().map(|f| f.name.clone()).collect();
        let mut e = engines_for(fns);
        for p in [false, true] {
            for q in [false, true] {
                for name in &names {
                    e.agree(name, &[Arg::B(p), Arg::B(q)]);
                }
            }
        }
        assert_eq!(e.agree("and_short", &[Arg::B(false), Arg::B(false)]), Outcome::Bool(false));
        assert_eq!(e.agree("and_short", &[Arg::B(true), Arg::B(false)]), Outcome::Trap("division by zero", 0));
        assert_eq!(e.agree("or_short", &[Arg::B(true), Arg::B(false)]), Outcome::Bool(true));
        e.check_in_browser();
    });
}

/// A host may hand an exported function any i32 for a `bool`; inside the module a bool is
/// always 0 or 1.
#[test]
fn bool_parameters_are_normalised_at_the_boundary() {
    let fns = vec![
        function("echo".into(), vec![param("p", Type::Bool)], Type::Bool, 1, ret(local(0))),
        function("same".into(), vec![param("p", Type::Bool), param("q", Type::Bool)], Type::Bool, 2, ret(cmp(CmpOp::Eq, local(0), local(1)))),
    ];
    let mut e = engines_for(fns);
    assert_eq!(e.vm.call("echo", &[Val::I32(7)]), Ok(Some(Val::I32(1))));
    assert_eq!(e.vm.call("echo", &[Val::I32(0)]), Ok(Some(Val::I32(0))));
    assert_eq!(e.vm.call("same", &[Val::I32(2), Val::I32(-1)]), Ok(Some(Val::I32(1))));
}

// ------------------------------------------------------------ random programs

/// xorshift64*: small, deterministic, good enough to shuffle test programs.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Int,
    Float,
    Bool,
}

impl Kind {
    fn ty(self) -> Type {
        match self {
            Kind::Int => Type::Int,
            Kind::Float => Type::Float,
            Kind::Bool => Type::Bool,
        }
    }
}

const SMALL_INTS: &[i64] = &[0, 1, 1, 2, 2, 3, -1, -2, -3, 4, 5, 7, 10, -10, 63, 64, 100, 1000];
const WILD_INTS: &[i64] = &[i64::MAX, i64::MIN, i64::MAX - 1, i64::MIN + 1, 1 << 31, 1 << 32, 3037000500, -3037000500, 1 << 62];
const SMALL_FLOATS: &[f64] = &[0.0, 1.0, -1.0, 0.5, 2.0, 2.5, -2.5, 3.0, 10.0, 0.1, -0.0];
const WILD_FLOATS: &[f64] = &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, 9.3e18, -9.3e18, 5e-324, 9007199254740993.0];

/// A function another generated function may call: id, parameter kinds, result kind.
type Callee = (FnId, Vec<Kind>, Kind);

/// Generates well-typed Core IR over the numeric core — the forms the checker produces, plus
/// a few it would not (a `Tee` into a variable the other operand reads) that the backend
/// must order correctly all the same.
struct Gen {
    rng: Rng,
    ints: Vec<u32>,
    floats: Vec<u32>,
    bools: Vec<u32>,
    nslots: u32,
    callees: Vec<Callee>,
    /// Share of constants and arguments taken from the extremes, in percent.
    wild: usize,
    /// Share of integer operations restricted to those that rarely trap, in percent: a
    /// program that always stops in its first statement tests little of its control flow.
    calm: usize,
}

impl Gen {
    fn fresh(&mut self) -> u32 {
        self.nslots += 1;
        self.nslots - 1
    }

    fn int_op(&mut self) -> BinOp {
        if self.rng.chance(self.calm) {
            self.rng.pick(&[BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::BitAnd, BinOp::BitOr, BinOp::BitXor])
        } else {
            self.rng.pick(INT_OPS).0
        }
    }

    fn int_const(&mut self) -> i64 {
        if self.rng.chance(self.wild) {
            self.rng.pick(WILD_INTS)
        } else {
            self.rng.pick(SMALL_INTS)
        }
    }

    fn float_const(&mut self) -> f64 {
        if self.rng.chance(self.wild) {
            self.rng.pick(WILD_FLOATS)
        } else {
            self.rng.pick(SMALL_FLOATS)
        }
    }

    fn expr(&mut self, kind: Kind, depth: u32) -> CExpr {
        match kind {
            Kind::Int => self.int_expr(depth),
            Kind::Float => self.float_expr(depth),
            Kind::Bool => self.bool_expr(depth),
        }
    }

    fn call(&mut self, kind: Kind, depth: u32) -> Option<CExpr> {
        let fitting: Vec<Callee> = self.callees.iter().filter(|c| c.2 == kind).cloned().collect();
        if fitting.is_empty() {
            return None;
        }
        let (fid, params, _) = fitting[self.rng.below(fitting.len())].clone();
        let args = params.iter().map(|k| self.expr(*k, depth)).collect();
        Some(CExpr::Call(fid, args, Vec::new(), Span::default()))
    }

    fn int_expr(&mut self, depth: u32) -> CExpr {
        let b = |e: CExpr| Box::new(e);
        if depth == 0 || self.rng.chance(25) {
            return if self.rng.chance(60) { local(self.rng.pick(&self.ints.clone())) } else { int(self.int_const()) };
        }
        let d = depth - 1;
        match self.rng.below(22) {
            0..=10 => {
                let op = self.int_op();
                bin(op, self.int_expr(d), self.int_expr(d))
            }
            11 => CExpr::Neg(b(self.int_expr(d)), Span::default()),
            12 => CExpr::Invert(b(self.int_expr(d))),
            13 => CExpr::IfExp(b(self.bool_expr(d)), b(self.int_expr(d)), b(self.int_expr(d))),
            14 => builtin(B::Abs, vec![self.int_expr(d)]),
            15 => {
                let conv = self.rng.pick(&[B::FloatToInt, B::Round, B::MathFloor, B::MathCeil, B::MathTrunc]);
                builtin(conv, vec![self.float_expr(d)])
            }
            16 => builtin(B::BoolToInt, vec![self.bool_expr(d)]),
            17 => builtin(B::MathGcd, vec![self.int_expr(d), self.int_expr(d)]),
            18 => {
                let which = self.rng.pick(&[B::MinOf, B::MaxOf]);
                let n = 2 + self.rng.below(2);
                builtin(which, vec![CExpr::List((0..n).map(|_| self.int_expr(d)).collect())])
            }
            // The left operand reads a variable that the right operand assigns: the left
            // value must be the one from before.
            19 => {
                let slot = self.rng.pick(&self.ints.clone());
                let op = self.int_op();
                bin(op, local(slot), CExpr::Tee(slot, b(self.int_expr(d))))
            }
            _ => self.call(Kind::Int, d).unwrap_or_else(|| self.int_expr(d)),
        }
    }

    fn float_expr(&mut self, depth: u32) -> CExpr {
        let b = |e: CExpr| Box::new(e);
        if depth == 0 || self.rng.chance(25) {
            return if self.rng.chance(60) { local(self.rng.pick(&self.floats.clone())) } else { float(self.float_const()) };
        }
        let d = depth - 1;
        match self.rng.below(16) {
            0..=7 => {
                let op = self.rng.pick(&[BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::Div, BinOp::FloorDiv, BinOp::Mod]);
                bin(op, self.float_expr(d), self.float_expr(d))
            }
            8 => CExpr::Neg(b(self.float_expr(d)), Span::default()),
            9 => CExpr::ToFloat(b(self.int_expr(d))),
            10 => CExpr::IfExp(b(self.bool_expr(d)), b(self.float_expr(d)), b(self.float_expr(d))),
            11 => {
                let f = self.rng.pick(&[B::Abs, B::MathFabs, B::MathSqrt]);
                builtin(f, vec![self.float_expr(d)])
            }
            12 => {
                let which = self.rng.pick(&[B::MinOf, B::MaxOf]);
                let n = 2 + self.rng.below(2);
                builtin(which, vec![CExpr::List((0..n).map(|_| self.float_expr(d)).collect())])
            }
            13 => {
                let slot = self.rng.pick(&self.floats.clone());
                let op = self.rng.pick(&[BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::Div, BinOp::FloorDiv, BinOp::Mod]);
                bin(op, local(slot), CExpr::Tee(slot, b(self.float_expr(d))))
            }
            _ => self.call(Kind::Float, d).unwrap_or_else(|| self.float_expr(d)),
        }
    }

    fn bool_expr(&mut self, depth: u32) -> CExpr {
        let b = |e: CExpr| Box::new(e);
        if depth == 0 || self.rng.chance(20) {
            return if self.rng.chance(70) { local(self.rng.pick(&self.bools.clone())) } else { boolean(self.rng.chance(50)) };
        }
        let d = depth - 1;
        match self.rng.below(18) {
            0..=3 => cmp(self.rng.pick(CMP_OPS).0, self.int_expr(d), self.int_expr(d)),
            4..=6 => cmp(self.rng.pick(CMP_OPS).0, self.float_expr(d), self.float_expr(d)),
            7 => cmp(self.rng.pick(&[CmpOp::Eq, CmpOp::Ne]), self.bool_expr(d), self.bool_expr(d)),
            8 => CExpr::And(b(self.bool_expr(d)), b(self.bool_expr(d))),
            9 => CExpr::Or(b(self.bool_expr(d)), b(self.bool_expr(d))),
            10 => CExpr::Not(b(self.bool_expr(d))),
            11 => {
                let kind = self.rng.pick(&[Kind::Int, Kind::Float, Kind::Bool]);
                CExpr::Truthy(b(self.expr(kind, d)))
            }
            12 => {
                let f = self.rng.pick(&[B::MathIsnan, B::MathIsinf]);
                builtin(f, vec![self.float_expr(d)])
            }
            13 => bin(self.rng.pick(&[BinOp::BitAnd, BinOp::BitOr, BinOp::BitXor]), self.bool_expr(d), self.bool_expr(d)),
            // A chained comparison as the checker writes it: `a < (t := b) and t < c`.
            14 | 15 => {
                let kind = self.rng.pick(&[Kind::Int, Kind::Float]);
                let t = self.fresh();
                let (first, second) = (self.rng.pick(CMP_OPS).0, self.rng.pick(CMP_OPS).0);
                let left = cmp(first, self.expr(kind, d), CExpr::Tee(t, b(self.expr(kind, d))));
                CExpr::And(b(left), b(cmp(second, local(t), self.expr(kind, d))))
            }
            16 => CExpr::IfExp(b(self.bool_expr(d)), b(self.bool_expr(d)), b(self.bool_expr(d))),
            _ => self.call(Kind::Bool, d).unwrap_or_else(|| self.bool_expr(d)),
        }
    }

    /// A value that is small whatever the variables hold: a loop bound.
    fn small_int(&mut self, lo: i64, hi: i64) -> CExpr {
        if self.rng.chance(70) {
            return int(lo + self.rng.below((hi - lo + 1) as usize) as i64);
        }
        let slot = self.rng.pick(&self.ints.clone());
        // Python's `%` with a positive divisor is never negative.
        bin(BinOp::Add, bin(BinOp::Mod, local(slot), int(hi - lo + 1)), int(lo))
    }

    fn block(&mut self, depth: u32, loops: u32, in_loop: bool) -> Vec<CStmt> {
        let n = 1 + self.rng.below(4);
        let mut out = Vec::new();
        for _ in 0..n {
            self.stmt(depth, loops, in_loop, &mut out);
        }
        out
    }

    fn stmt(&mut self, depth: u32, loops: u32, in_loop: bool, out: &mut Vec<CStmt>) {
        let choice = self.rng.below(if depth == 0 { 8 } else { 16 });
        match choice {
            0..=2 => {
                let slot = self.rng.pick(&self.ints.clone());
                out.push(CStmt::Store(Root::Local(slot), self.int_expr(2)));
            }
            3 => {
                let slot = self.rng.pick(&self.floats.clone());
                out.push(CStmt::Store(Root::Local(slot), self.float_expr(2)));
            }
            4 => {
                let slot = self.rng.pick(&self.bools.clone());
                out.push(CStmt::Store(Root::Local(slot), self.bool_expr(2)));
            }
            // `a, b = b, a + 1`: all of the right side is evaluated before anything is stored.
            5 => {
                let kind = self.rng.pick(&[Kind::Int, Kind::Float]);
                let pool = if kind == Kind::Int { self.ints.clone() } else { self.floats.clone() };
                let (x, y) = (self.rng.pick(&pool), self.rng.pick(&pool));
                let t = self.fresh();
                out.push(CStmt::Store(Root::Local(t), CExpr::Tuple(vec![self.expr(kind, 2), self.expr(kind, 2)])));
                for (i, target) in [x, y].into_iter().enumerate() {
                    let element = CExpr::Index(Box::new(local(t)), Box::new(int(i as i64)), Span::default());
                    out.push(CStmt::Store(Root::Local(target), element));
                }
            }
            6 if !self.rng.chance(self.calm) => out.push(CStmt::Assert(self.bool_expr(2), None, Span::default(), String::new())),
            7 => {
                let kind = self.rng.pick(&[Kind::Int, Kind::Float, Kind::Bool]);
                out.push(CStmt::Expr(self.expr(kind, 2)));
            }
            8..=10 => {
                let cond = self.bool_expr(2);
                let then = self.block(depth - 1, loops, in_loop);
                let els = if self.rng.chance(50) { self.block(depth - 1, loops, in_loop) } else { Vec::new() };
                out.push(CStmt::If(cond, then, els));
            }
            11 | 12 if loops > 0 => {
                // The bounds are small, and the body cannot change how often the loop runs.
                let own = self.rng.chance(70);
                let var = if own { self.fresh() } else { self.rng.pick(&self.ints.clone()) };
                let (start, stop, step) = if self.rng.chance(60) {
                    // A loop that certainly runs a few times, so that `break`, `continue` and
                    // assignments in its body have later iterations to affect.
                    let first = self.rng.below(3) as i64;
                    let count = 2 + self.rng.below(5) as i64;
                    if self.rng.chance(75) {
                        (int(first), int(first + count), int(self.rng.pick(&[1, 1, 2])))
                    } else {
                        (int(first + count), int(first), int(self.rng.pick(&[-1, -1, -2])))
                    }
                } else {
                    let step = if self.rng.chance(self.calm) {
                        int(self.rng.pick(&[1, 1, 2, -1]))
                    } else if self.rng.chance(75) {
                        int(self.rng.pick(&[1, 1, 1, 2, 3, -1, -1, -2, 0, i64::MAX, i64::MIN]))
                    } else {
                        self.small_int(-2, 2)
                    };
                    (self.small_int(-3, 3), self.small_int(-4, 6), step)
                };
                // A loop variable of its own is only assigned if the loop runs: it is
                // readable inside the body and nowhere else.
                if own {
                    self.ints.push(var);
                }
                let body = self.block(depth - 1, loops - 1, true);
                if own {
                    self.ints.pop();
                }
                out.push(CStmt::ForRange { var: Root::Local(var), start, stop, step, body, span: Span::default() });
            }
            13 if loops > 0 => {
                // `while guard < k and cond:` with the guard bumped first, so `continue`
                // cannot spin for ever.
                let guard = self.fresh();
                out.push(CStmt::Store(Root::Local(guard), int(0)));
                let limit = 1 + self.rng.below(5) as i64;
                let cond = CExpr::And(Box::new(cmp(CmpOp::Lt, local(guard), int(limit))), Box::new(self.bool_expr(2)));
                let mut body = vec![CStmt::Store(Root::Local(guard), bin(BinOp::Add, local(guard), int(1)))];
                body.extend(self.block(depth - 1, loops - 1, true));
                out.push(CStmt::While(cond, body));
            }
            14 if in_loop => {
                let jump = if self.rng.chance(50) { CStmt::Break } else { CStmt::Continue };
                if self.rng.chance(80) {
                    out.push(CStmt::If(self.bool_expr(2), vec![jump], Vec::new()));
                } else {
                    out.push(jump);
                }
            }
            _ => {
                let slot = self.rng.pick(&self.ints.clone());
                out.push(CStmt::Store(Root::Local(slot), self.int_expr(3)));
            }
        }
    }
}

/// Parameters of every generated function: two of each kind, in slots 0..6.
const PARAMS: &[Kind] = &[Kind::Int, Kind::Int, Kind::Float, Kind::Float, Kind::Bool, Kind::Bool];

fn generated_params() -> Vec<ParamInfo> {
    PARAMS.iter().enumerate().map(|(i, k)| param(&format!("p{}", i), k.ty())).collect()
}

fn random_args(rng: &mut Rng, wild: usize) -> Vec<Arg> {
    PARAMS
        .iter()
        .map(|k| match k {
            Kind::Int => Arg::I(if rng.chance(wild) { rng.pick(INTS) } else { rng.pick(SMALL_INTS) }),
            Kind::Float => Arg::F(if rng.chance(wild) { rng.pick(FLOATS) } else { rng.pick(SMALL_FLOATS) }),
            Kind::Bool => Arg::B(rng.chance(50)),
        })
        .collect()
}

/// Random expressions: operand order, trap priority, temporaries, calls.
#[test]
fn random_expressions_agree() {
    on_big_stack(|| {
        let mut rng = Rng(0x1D15_C0DE_2026);
        let mut outcomes = [0usize; 2];
        for round in 0..40 {
            let wild = [5, 15, 40][round % 3];
            let mut fns: Vec<Function> = Vec::new();
            let mut callees: Vec<Callee> = Vec::new();
            for i in 0..60 {
                let kind = [Kind::Int, Kind::Float, Kind::Bool][i % 3];
                let mut g = Gen { rng: Rng(rng.next() | 1), ints: vec![0, 1], floats: vec![2, 3], bools: vec![4, 5], nslots: 6, callees: callees.clone(), wild, calm: 0 };
                let depth = 1 + g.rng.below(5) as u32;
                let body = ret(g.expr(kind, depth));
                fns.push(function(format!("f{}", i), generated_params(), kind.ty(), g.nslots, body));
                if callees.len() < 12 {
                    callees.push((i as FnId, PARAMS.to_vec(), kind));
                }
            }
            let mut e = engines_for(fns);
            for i in 0..60 {
                for _ in 0..25 {
                    let args = random_args(&mut rng, wild);
                    let trapped = matches!(e.agree(&format!("f{}", i), &args), Outcome::Trap(..));
                    outcomes[trapped as usize] += 1;
                }
            }
            e.check_in_browser();
        }
        println!("random expressions: {} results and {} traps compared", outcomes[0], outcomes[1]);
        assert!(outcomes[0] > 15000 && outcomes[1] > 5000, "{} results, {} traps", outcomes[0], outcomes[1]);
    });
}

/// Random statements: assignments, tuple swaps, `if`, `for`-range, `while`, `break`,
/// `continue`, `assert`, early `return`.
#[test]
fn random_programs_agree() {
    on_big_stack(|| {
        let mut rng = Rng(0xA07_5EED_0001);
        let mut outcomes = [0usize; 2];
        for round in 0..60 {
            let wild = [2, 6, 20][round % 3];
            let calm = [95, 75, 0][round % 3];
            let mut fns: Vec<Function> = Vec::new();
            let mut callees: Vec<Callee> = Vec::new();
            // A few expression-only helpers the programs can call.
            for i in 0..6 {
                let kind = [Kind::Int, Kind::Float, Kind::Bool][i % 3];
                let mut g = Gen { rng: Rng(rng.next() | 1), ints: vec![0, 1], floats: vec![2, 3], bools: vec![4, 5], nslots: 6, callees: Vec::new(), wild, calm };
                let body = ret(g.expr(kind, 2));
                fns.push(function(format!("helper{}", i), generated_params(), kind.ty(), g.nslots, body));
                callees.push((i as FnId, PARAMS.to_vec(), kind));
            }
            for i in 0..25 {
                let kind = [Kind::Int, Kind::Float, Kind::Bool][i % 3];
                // Locals 6..12: three ints, two floats, a bool, all assigned up front.
                let mut g = Gen { rng: Rng(rng.next() | 1), ints: vec![0, 1, 6, 7, 8], floats: vec![2, 3, 9, 10], bools: vec![4, 5, 11], nslots: 12, callees: callees.clone(), wild, calm };
                let mut body = vec![
                    CStmt::Store(Root::Local(6), int(0)),
                    CStmt::Store(Root::Local(7), bin(BinOp::BitAnd, local(0), int(15))),
                    CStmt::Store(Root::Local(8), int(1)),
                    CStmt::Store(Root::Local(9), float(0.0)),
                    CStmt::Store(Root::Local(10), local(2)),
                    CStmt::Store(Root::Local(11), boolean(false)),
                ];
                body.extend(g.block(3, 2, false));
                if g.rng.chance(30) {
                    let early = ret(g.expr(kind, 2));
                    body.push(CStmt::If(g.bool_expr(2), early, Vec::new()));
                    body.extend(g.block(2, 1, false));
                }
                body.extend(ret(g.expr(kind, 2)));
                fns.push(function(format!("f{}", i), generated_params(), kind.ty(), g.nslots, body));
            }
            let mut e = engines_for(fns);
            for i in 0..25 {
                for _ in 0..12 {
                    let args = random_args(&mut rng, wild);
                    let trapped = matches!(e.agree(&format!("f{}", i), &args), Outcome::Trap(..));
                    outcomes[trapped as usize] += 1;
                }
            }
            e.check_in_browser();
        }
        println!("random programs: {} results and {} traps compared", outcomes[0], outcomes[1]);
        assert!(outcomes[0] > 3000 && outcomes[1] > 3000, "{} results, {} traps", outcomes[0], outcomes[1]);
    });
}

// -------------------------------------------------------------- not supported

/// A function outside the numeric core is left out, with the reason — and so is every
/// function that calls it. What is supported next to it is still compiled.
#[test]
fn unsupported_functions_are_left_out_with_a_reason() {
    on_big_stack(|| {
        let e = Engines::from_source(&read("tests/wasm_backend/unsupported.iris"));
        let reason = |name: &str| -> String {
            assert!(!e.by_name.contains_key(name), "`{}` must not be in the module", name);
            match e.out.skipped.iter().find(|s| s.name == name) {
                Some(s) => s.reason.clone(),
                None => panic!("`{}` is neither compiled nor reported", name),
            }
        };
        let expect = |name: &str, fragment: &str| {
            let r = reason(name);
            assert!(r.contains(fragment), "`{}` was left out because: {}\n  expected the reason to mention: {}", name, r, fragment);
        };
        expect("takes_text", "parameter `name` has type `str` (strings are not compiled yet)");
        expect("returns_text", "it returns `str` (strings are not compiled yet)");
        expect("builds_list", "builds a list");
        expect("returns_pair", "it returns `tuple[int, int]` (collections are not compiled yet)");
        expect("makes_point", "creates a `Point`");
        expect("area", "parameter `s` has type `Shape` (classes and enums are not compiled yet)");
        expect("picks", "uses `match`");
        expect("maybe", "it returns `int?`");
        expect("parses", "parameter `text` has type `str`");
        expect("prints", "calls the built-in `print`");
        expect("reads_global", "reads the module-level variable `LIMIT`");
        expect("float_power", "raises a float to a power");
        expect("sine", "calls the built-in `math.sin`");
        expect("bump", "parameter `n` is `mut`");
        expect("calls_bump", "passes a `mut` argument to `bump`");
        expect("first", "parameter `fallback` has type `T` (generic functions are not compiled yet)");
        expect("spells", "loops over a collection");
        expect("explains", "builds an `assert` message");
        expect("uses_closure", "function value");
        // Calling something unsupported is contagious, to any depth, and says why.
        expect("calls_unsupported", "calls `builds_list`, which is not compiled: builds a list");
        expect("calls_twice_removed", "calls `calls_unsupported`, which is not compiled: calls `builds_list`");
        // The rest of the file is compiled, and only that.
        let mut compiled: Vec<&str> = e.out.functions.iter().map(|f| f.name.as_str()).collect();
        compiled.sort();
        assert_eq!(compiled, ["doubled", "tripled"]);
        assert_eq!(e.vm.module().function_exports(), ["doubled", "tripled"]);
        let mut e = e;
        assert_eq!(e.agree("tripled", &[Arg::I(14)]), Outcome::Int(42));
    });
}

/// Mutual recursion is fine as long as every function in the cycle is supported; one
/// unsupported member takes the whole cycle out.
#[test]
fn cycles_are_supported_or_left_out_together() {
    on_big_stack(|| {
        let source = "
def ping(n: int) -> int:
    return 0 if n <= 0 else pong(n - 1) + 1

def pong(n: int) -> int:
    return 0 if n <= 0 else ping(n - 1) + 1

def tick(n: int) -> int:
    return 0 if n <= 0 else tock(n - 1) + 1

def tock(n: int) -> int:
    print(n)
    return 0 if n <= 0 else tick(n - 1) + 1
";
        let mut e = Engines::from_source(source);
        assert_eq!(e.agree("ping", &[Arg::I(9)]), Outcome::Int(9));
        let mut skipped: Vec<(&str, &str)> = e.out.skipped.iter().map(|s| (s.name.as_str(), s.reason.as_str())).collect();
        skipped.sort();
        assert_eq!(skipped.len(), 2, "{:?}", skipped);
        assert_eq!(skipped[0].0, "tick");
        assert!(skipped[0].1.starts_with("calls `tock`, which is not compiled: calls the built-in `print`"), "{}", skipped[0].1);
        assert_eq!(skipped[1].0, "tock");
    });
}

/// The module's own exports (`iris_trap`, `iris_trap_line`) cannot be shadowed by a function.
#[test]
fn reserved_export_names_are_refused() {
    on_big_stack(|| {
        let mut e = Engines::from_source("def iris_trap(n: int) -> int:\n    return n\n\ndef uses_it(n: int) -> int:\n    return iris_trap(n) + 1\n\ndef fine(n: int) -> int:\n    return n + 1\n");
        assert_eq!(e.vm.module().function_exports(), ["fine"]);
        assert!(e.why_skipped("iris_trap").contains("reserved"), "{}", e.why_skipped("iris_trap"));
        assert!(e.why_skipped("uses_it").starts_with("calls `iris_trap`, which is not compiled"), "{}", e.why_skipped("uses_it"));
        assert_eq!(e.agree("fine", &[Arg::I(1)]), Outcome::Int(2));
    });
}

// -------------------------------------------------------------- module shape

#[test]
fn the_module_carries_only_what_is_used() {
    on_big_stack(|| {
        let plain = Engines::from_source("def twice(n: int) -> int:\n    return n + n\n");
        let m = plain.vm.module();
        assert_eq!(m.function_exports(), ["twice"]);
        assert_eq!(m.signature("twice"), Some((vec![VT::I64], vec![VT::I64])));
        // The trap reporter and the function itself; no arithmetic helpers.
        assert_eq!(m.function_count(), 2);
        assert_eq!(plain.vm.global(wasm_backend::TRAP_GLOBAL), Some(Val::I32(0)));
        assert_eq!(plain.vm.global(wasm_backend::TRAP_LINE_GLOBAL), Some(Val::I32(0)));
        let names: Vec<&String> = m.function_names.values().collect();
        assert!(names.iter().any(|n| *n == "twice") && names.iter().any(|n| *n == "iris.trap"), "{:?}", names);
        assert!(plain.out.wasm.len() < 200, "a one-line function compiled to {} bytes", plain.out.wasm.len());

        let helpers = Engines::from_source("def f(a: int, b: int) -> int:\n    return a * b + a ** b + math.gcd(a, b)\n");
        assert_eq!(helpers.vm.module().function_count(), 5);

        // Functions of other modules are compiled when called, but only the entry file's
        // own functions are exported.
        let mut files = HashMap::new();
        files.insert("main.iris".to_string(), "from lib.util import half\n\ndef quarter(n: int) -> int:\n    return half(half(n))\n".to_string());
        files.insert("lib/util.iris".to_string(), "def half(n: int) -> int:\n    return n // 2\n\ndef unused(n: int) -> int:\n    return n\n".to_string());
        let checked = driver::compile(&Project::from_bundle(files, "main.iris".to_string()), &HashMap::new(), &[]);
        assert!(!diag::has_errors(&checked.diags));
        let exports = driver::entry_functions(&checked);
        let mut e = Engines::new(checked.program, &exports);
        assert_eq!(e.vm.module().function_exports(), ["quarter"]);
        assert_eq!(e.vm.module().function_count(), 3);
        assert_eq!(e.agree("quarter", &[Arg::I(-9)]), Outcome::Int(-3));
    });
}

/// A trap names the line it happened on, also when it happens in a callee.
#[test]
fn traps_report_their_source_line() {
    on_big_stack(|| {
        let source = "def inner(a: int, b: int) -> int:
    c = a + 1
    return c // b

def outer(a: int, b: int) -> int:
    x = inner(a, b)
    assert x != 7, \"seven\"
    return x
";
        let mut e = Engines::from_source(source);
        assert_eq!(e.agree("outer", &[Arg::I(i64::MAX), Arg::I(1)]), Outcome::Trap("overflow", 2));
        assert_eq!(e.agree("outer", &[Arg::I(1), Arg::I(0)]), Outcome::Trap("division by zero", 3));
        assert_eq!(e.agree("outer", &[Arg::I(13), Arg::I(2)]), Outcome::Trap("assert", 7));
        assert_eq!(e.agree("outer", &[Arg::I(11), Arg::I(2)]), Outcome::Int(6));
        e.check_in_browser();
    });
}

// ------------------------------------------------------------------ the CLI

fn iris() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_iris"));
    c.current_dir(root()).env("IRIS_QUIET", "1").env("IRIS_SEED", "42").env_remove("IRIS_PROVIDER").env_remove("IRIS_MODEL");
    c
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("iris-wasm-{}-{}", std::process::id(), name));
    std::fs::create_dir_all(&dir).expect("cannot create a scratch directory");
    dir
}

/// Compare with a golden file under `tests/wasm_backend/` (IRIS_BLESS=1 rewrites it).
fn assert_golden(rel: &str, got: &str) {
    let path = root().join(rel);
    if std::env::var("IRIS_BLESS").is_ok() {
        std::fs::write(&path, got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).map(|s| s.replace("\r\n", "\n")).unwrap_or_default();
    if got != want {
        let line = got.lines().zip(want.lines()).position(|(a, b)| a != b).unwrap_or(got.lines().count().min(want.lines().count()));
        panic!("{} differs at line {}\n  got:      {}\n  expected: {}\n--- full output ---\n{}", rel, line + 1, got.lines().nth(line).unwrap_or("<end>"), want.lines().nth(line).unwrap_or("<end>"), got);
    }
}

#[test]
fn cli_builds_a_module() {
    let dir = scratch("build");
    let wasm = dir.join("kernels.wasm");
    let out = iris().args(["build", "tests/wasm_backend/kernels.iris", "--target", "wasm", "-o"]).arg(&wasm).output().expect("cannot run iris");
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{}\n{}", stdout, stderr);
    assert!(stdout.contains("function(s) compiled ahead of time to WebAssembly"), "{}", stdout);
    assert!(stdout.contains("  export def mandelbrot(cx: float, cy: float, limit: int) -> int"), "{}", stdout);
    assert!(stdout.contains("  export def spin(n: int)\n"), "{}", stdout);
    assert!(stderr.contains("warning[W0901]: `main` is not yet supported by the AOT backend: calls the built-in `print`"), "{}", stderr);
    assert!(stderr.contains("--> tests/wasm_backend/kernels.iris:"), "{}", stderr);
    // The file on disk is the module the in-process tests exercise.
    let bytes = std::fs::read(&wasm).expect("the module was not written");
    let module = Module::load(&bytes).unwrap_or_else(|e| panic!("the module does not validate: {}", e));
    let exports = module.function_exports();
    assert!(exports.contains(&"fib".to_string()) && !exports.contains(&"main".to_string()), "{:?}", exports);
    let mut vm = Instance::new(module);
    assert_eq!(vm.call("fib", &[Val::I64(20)]), Ok(Some(Val::I64(6765))));
    assert_eq!(vm.call("hypot", &[Val::F64(3.0), Val::F64(4.0)]), Ok(Some(Val::F64(5.0))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_reports_what_is_not_supported() {
    let dir = scratch("unsupported");
    let wasm = dir.join("unsupported.wasm");
    let out = iris().args(["build", "tests/wasm_backend/unsupported.iris", "--target", "wasm", "-o"]).arg(&wasm).output().expect("cannot run iris");
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{}\n{}", stdout, stderr);
    // One warning per function that was left out, each naming the function and the reason.
    assert_eq!(stderr.matches("is not yet supported by the AOT backend: ").count(), 21, "{}", stderr);
    assert_golden("tests/wasm_backend/unsupported.err", &stderr);
    assert!(stdout.contains("  export def doubled(n: int) -> int\n  export def tripled(n: int) -> int\n"), "{}", stdout);
    assert!(stdout.contains("left out: 21 function(s) not yet supported by the AOT backend"), "{}", stdout);
    assert!(stdout.contains("note: top-level statements are not part of the module"), "{}", stdout);
    let module = Module::load(&std::fs::read(&wasm).unwrap()).unwrap();
    assert_eq!(module.function_exports(), ["doubled", "tripled"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_refuses_to_build_nothing() {
    let dir = scratch("nothing");
    let source = dir.join("words.iris");
    std::fs::write(&source, "def shout(text: str) -> str:\n    return text.upper()\n").unwrap();
    let wasm = dir.join("words.wasm");
    let out = iris().arg("build").arg(&source).args(["--target", "wasm", "-o"]).arg(&wasm).output().expect("cannot run iris");
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{}", stderr);
    assert!(stderr.contains("`shout` is not yet supported by the AOT backend: parameter `text` has type `str`"), "{}", stderr);
    assert!(stderr.contains("error: nothing to build"), "{}", stderr);
    assert!(!wasm.exists(), "no module must be written when nothing was compiled");
    // A program with errors is not built either.
    std::fs::write(&source, "def broken(n: int) -> int:\n    return n + \"1\"\n").unwrap();
    let out = iris().arg("build").arg(&source).args(["--target", "wasm", "-o"]).arg(&wasm).output().expect("cannot run iris");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("error[E"), "{}", text(&out.stderr));
    assert!(!wasm.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Build the kernels with the CLI and hand them, as base64 text, to an Iris program that
/// loads them into a page. Returns that program's output.
fn run_in_browser(script: &str, dir: &Path) -> std::process::Output {
    let wasm = dir.join("kernels.wasm");
    let built = iris().args(["build", "tests/wasm_backend/kernels.iris", "--target", "wasm", "-o"]).arg(&wasm).output().expect("cannot run iris");
    assert!(built.status.success(), "{}", text(&built.stderr));
    let encoded = dir.join("kernels.wasm.b64");
    std::fs::write(&encoded, iris_rt::net::base64_encode(&std::fs::read(&wasm).unwrap())).unwrap();
    iris().args(["run", script, "--"]).arg(&encoded).arg("tests/wasm_backend/kernels.iris").output().expect("cannot run iris")
}

/// The compiled kernels in a real WebAssembly engine, call by call against the interpreter.
/// Needs Edge/Chrome: opt in with IRIS_TEST_BROWSER=1.
#[test]
fn compiled_kernels_agree_in_a_browser() {
    if std::env::var("IRIS_TEST_BROWSER").is_err() {
        return;
    }
    let dir = scratch("browser");
    let out = run_in_browser("tests/wasm_backend/browser.iris", &dir);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{}\n{}", stdout, stderr);
    assert!(!stdout.contains("MISMATCH"), "{}", stdout);
    assert_golden("tests/wasm_backend/browser.out", &stdout);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Not a test of correctness: prints how much faster the compiled kernels run in the browser
/// than in the interpreter. Run it on a release build:
///
///     IRIS_TEST_BROWSER=1 IRIS_WASM_SPEED=1 cargo test --release --test wasm_backend speed -- --nocapture
#[test]
fn speed_against_the_interpreter() {
    if std::env::var("IRIS_TEST_BROWSER").is_err() || std::env::var("IRIS_WASM_SPEED").is_err() {
        return;
    }
    let dir = scratch("speed");
    let out = run_in_browser("tests/wasm_backend/speed.iris", &dir);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{}\n{}", stdout, stderr);
    println!("{}", stdout);
    let _ = std::fs::remove_dir_all(&dir);
}
