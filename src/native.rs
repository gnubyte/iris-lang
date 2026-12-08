//! Runtime support for ahead-of-time compiled programs.
//!
//! `iris build --aot` translates every function of a checked program from
//! Core IR into Rust source (see `aot.rs`) and compiles it with `rustc`
//! against this runtime. The generated code calls the helpers below.
//!
//! Two rules keep compiled code and the interpreter indistinguishable:
//!
//! * Fast paths are written here for the common case only (two ints, a list
//!   and an in-range index, ...). Everything else — and every error — goes
//!   through the very function the interpreter uses, so results, messages and
//!   source positions are the same by construction.
//! * A compiled function is attached to a program only when that program's
//!   sources are byte-for-byte the ones it was compiled from (`attach`).
//!   Otherwise the function simply runs in the interpreter.

pub use crate::ast::{BinOp, CmpOp};
pub use crate::diag::Span;
pub use crate::interp::{Interp, Unwind, R};
pub use crate::ir::{FmtSpec, B};
pub use crate::types::Type;
pub use crate::value::{Dict, Value};
pub use std::sync::{Arc, OnceLock};

use crate::diag::Sources;
use crate::ir::Program;
use crate::value::{Closure, EnumVal, TaskCell, TaskState};
use std::sync::Mutex;

/// A compiled function as the interpreter's dispatcher calls it: the frame
/// (arguments first) and the captured values go in, the result and the frame
/// (from which `mut` parameters are read back) come out.
pub type NativeFn = fn(&Interp, Vec<Value>, &[Value]) -> R<(Value, Vec<Value>)>;

pub struct NativeTable {
    pub fingerprint: u64,
    pub fns: &'static [(u32, NativeFn)],
}

static TABLE: OnceLock<NativeTable> = OnceLock::new();

pub const NOSPAN: Span = Span { file: 0, lo: 0, hi: 0 };

static NONE: Value = Value::None;

/// Identity of a program: FNV-1a over the text of every source file in load
/// order (paths are left out — a bundle stores them relative to the project).
pub fn fingerprint(sources: &Sources) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut eat = |bytes: &[u8]| {
        for b in bytes {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    };
    for f in &sources.files {
        eat(&(f.text.len() as u64).to_le_bytes());
        eat(f.text.as_bytes());
    }
    h
}

pub fn register(fingerprint: u64, fns: &'static [(u32, NativeFn)]) {
    let _ = TABLE.set(NativeTable { fingerprint, fns });
}

/// Whether this process carries compiled functions at all.
pub fn available() -> bool {
    TABLE.get().is_some()
}

/// Attach the compiled functions to a freshly checked program — only if it is
/// exactly the program they were compiled from. Returns how many were attached.
pub fn attach(prog: &mut Program) -> usize {
    let Some(t) = TABLE.get() else { return 0 };
    if std::env::var("IRIS_NO_NATIVE").map(|v| v == "1").unwrap_or(false) {
        return 0;
    }
    if fingerprint(&prog.sources) != t.fingerprint {
        return 0;
    }
    let mut n = 0;
    for (fid, f) in t.fns {
        if let Some(func) = prog.fns.get_mut(*fid as usize) {
            func.native = Some(*f);
            n += 1;
        }
    }
    n
}

/// Entry point of an ahead-of-time compiled executable.
#[cfg(not(target_arch = "wasm32"))]
pub fn main(bundle: &'static str, fingerprint: u64, fns: &'static [(u32, NativeFn)]) -> ! {
    register(fingerprint, fns);
    let args: Vec<String> = std::env::args().collect();
    let run = move || match crate::driver::bundle_project(bundle) {
        Some(project) => crate::driver::run_embedded(project, args.get(1..).unwrap_or(&[]).to_vec()),
        None => {
            eprintln!("error: the program embedded in this executable is damaged");
            70
        }
    };
    let handle = std::thread::Builder::new().stack_size(crate::interp::MAIN_STACK).spawn(run).expect("cannot start the main thread");
    let code = handle.join().unwrap_or(70);
    std::process::exit(code);
}

// ------------------------------------------------------------------ calls

/// A direct call between compiled functions: the recursion guard, the
/// time-limit tick and the stack-trace line the interpreter would record.
#[inline(always)]
pub fn call<T>(it: &Interp, span: Span, fid: u32, f: impl FnOnce() -> R<T>) -> R<T> {
    let d = it.enter(span)?;
    let r = f();
    it.leave(d);
    match r {
        Ok(v) => Ok(v),
        Err(e) => Err(it.note_frame(e, fid, span)),
    }
}

/// A call through the dispatcher (the callee is interpreted).
pub fn call_dyn(it: &Interp, fid: u32, args: Vec<Value>, span: Span) -> R<Value> {
    let (v, frame) = it.call(fid, args, &[], span)?;
    it.give_frame(frame);
    Ok(v)
}

pub fn call_goal(it: &Interp, gid: u32, args: Vec<Value>, span: Span) -> R<Value> {
    crate::goal::call_goal(it, gid as usize, args, span)
}

#[inline]
pub fn cap(caps: &[Value], i: usize) -> Value {
    caps.get(i).cloned().unwrap_or(Value::None)
}

pub fn closure(fid: u32, captures: Vec<Value>) -> Value {
    Value::Func(Arc::new(Closure { func: fid, captures }))
}

/// A builtin with its arguments (uses the interpreter's pooled argument vectors).
#[inline]
pub fn b<const N: usize>(it: &Interp, b: B, args: [Value; N], span: Span) -> R<Value> {
    let mut a = it.take_frame();
    a.extend(args);
    let r = it.call_builtin(b, &mut a, span);
    it.give_frame(a);
    r
}

// ------------------------------------------------------------- arithmetic

#[cold]
#[inline(never)]
fn int_slow(it: &Interp, op: BinOp, a: i64, b: i64, span: Span) -> R<i64> {
    it.binary(op, Value::Int(a), Value::Int(b), span).map(|v| v.as_int())
}

#[cold]
#[inline(never)]
fn float_slow(it: &Interp, op: BinOp, a: f64, b: f64, span: Span) -> R<f64> {
    it.binary(op, Value::Float(a), Value::Float(b), span).map(|v| v.as_float())
}

#[inline(always)]
pub fn add(it: &Interp, a: i64, b: i64, span: Span) -> R<i64> {
    match a.checked_add(b) {
        Some(v) => Ok(v),
        None => int_slow(it, BinOp::Add, a, b, span),
    }
}

#[inline(always)]
pub fn sub(it: &Interp, a: i64, b: i64, span: Span) -> R<i64> {
    match a.checked_sub(b) {
        Some(v) => Ok(v),
        None => int_slow(it, BinOp::Sub, a, b, span),
    }
}

#[inline(always)]
pub fn mul(it: &Interp, a: i64, b: i64, span: Span) -> R<i64> {
    match a.checked_mul(b) {
        Some(v) => Ok(v),
        None => int_slow(it, BinOp::Mul, a, b, span),
    }
}

#[inline(always)]
pub fn floordiv(it: &Interp, a: i64, b: i64, span: Span) -> R<i64> {
    if b != 0 {
        if let Some(v) = crate::interp::floor_div(a, b) {
            return Ok(v);
        }
    }
    int_slow(it, BinOp::FloorDiv, a, b, span)
}

#[inline(always)]
pub fn imod(it: &Interp, a: i64, b: i64, span: Span) -> R<i64> {
    if b != 0 {
        if let Some(v) = crate::interp::py_mod(a, b) {
            return Ok(v);
        }
    }
    int_slow(it, BinOp::Mod, a, b, span)
}

pub fn ipow(it: &Interp, a: i64, b: i64, span: Span) -> R<i64> {
    it.binary(BinOp::Pow, Value::Int(a), Value::Int(b), span).map(|v| v.as_int())
}

pub fn shl(it: &Interp, a: i64, b: i64, span: Span) -> R<i64> {
    it.binary(BinOp::Shl, Value::Int(a), Value::Int(b), span).map(|v| v.as_int())
}

pub fn shr(it: &Interp, a: i64, b: i64, span: Span) -> R<i64> {
    it.binary(BinOp::Shr, Value::Int(a), Value::Int(b), span).map(|v| v.as_int())
}

#[inline(always)]
pub fn ineg(it: &Interp, a: i64, span: Span) -> R<i64> {
    match a.checked_neg() {
        Some(v) => Ok(v),
        None => it.neg(Value::Int(a), span).map(|v| v.as_int()),
    }
}

#[inline(always)]
pub fn iabs(it: &Interp, a: i64, span: Span) -> R<i64> {
    match a.checked_abs() {
        Some(v) => Ok(v),
        None => b(it, B::Abs, [Value::Int(a)], span).map(|v| v.as_int()),
    }
}

/// `/` on numbers (always a float).
#[inline(always)]
pub fn fdiv(it: &Interp, a: f64, b: f64, span: Span) -> R<f64> {
    if b == 0.0 {
        return float_slow(it, BinOp::Div, a, b, span);
    }
    Ok(a / b)
}

#[inline(always)]
pub fn ffloordiv(it: &Interp, a: f64, b: f64, span: Span) -> R<f64> {
    if b == 0.0 {
        return float_slow(it, BinOp::FloorDiv, a, b, span);
    }
    Ok((a / b).floor())
}

#[inline(always)]
pub fn fmod(it: &Interp, a: f64, b: f64, span: Span) -> R<f64> {
    if b == 0.0 {
        return float_slow(it, BinOp::Mod, a, b, span);
    }
    Ok(a - b * (a / b).floor())
}

/// Float equality as Iris defines it (`nan == nan`).
#[inline(always)]
pub fn feq(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

#[inline(always)]
pub fn sqrt(it: &Interp, x: f64, span: Span) -> R<f64> {
    if x < 0.0 {
        return b(it, B::MathSqrt, [Value::Float(x)], span).map(|v| v.as_float());
    }
    Ok(x.sqrt())
}

// ------------------------------------------------------------ comparisons

#[inline]
pub fn cmp(op: CmpOp, l: &Value, r: &Value) -> bool {
    crate::interp::compare_vals(op, l, r)
}

#[inline]
pub fn eq(l: &Value, r: &Value) -> bool {
    l == r
}

/// `item in container`
#[inline]
pub fn is_in(item: &Value, container: &Value) -> bool {
    crate::interp::contains(container, item)
}

// ------------------------------------------------------------- containers

#[inline(always)]
pub fn field(o: &Value, i: u32) -> &Value {
    match o {
        Value::Obj(obj) => match obj.fields.get(i as usize) {
            Some(v) => v,
            None => &NONE,
        },
        _ => &NONE,
    }
}

#[inline(always)]
pub fn at(xs: &[Value], i: usize) -> &Value {
    match xs.get(i) {
        Some(v) => v,
        None => &NONE,
    }
}

#[inline]
pub fn len(v: &Value) -> i64 {
    match v {
        Value::List(x) | Value::Tuple(x) => x.len() as i64,
        Value::Str(x) => {
            if x.is_ascii() {
                x.len() as i64
            } else {
                x.chars().count() as i64
            }
        }
        Value::Dict(d) | Value::Set(d) => d.len() as i64,
        _ => 0,
    }
}

/// `c[i]` with an integer index.
#[inline]
pub fn index_int(it: &Interp, c: &Value, i: i64, span: Span) -> R<Value> {
    if let Value::List(items) = c {
        let n = items.len() as i64;
        let j = if i < 0 { i + n } else { i };
        if j >= 0 && j < n {
            return Ok(items[j as usize].clone());
        }
    }
    it.index(c, &Value::Int(i), span)
}

/// `&c[i]` for a list: the element is borrowed in place, nothing is copied.
#[inline]
pub fn index_ref<'a>(it: &Interp, c: &'a Value, i: i64, span: Span) -> R<&'a Value> {
    if let Value::List(items) | Value::Tuple(items) = c {
        let n = items.len() as i64;
        let j = if i < 0 { i + n } else { i };
        if j >= 0 && j < n {
            return Ok(&items[j as usize]);
        }
    }
    // Out of range: the shared code produces the trap.
    match it.index(c, &Value::Int(i), span) {
        Err(e) => Err(e),
        Ok(_) => Err(it.mk_trap(span, format!("cannot borrow an element of {}", c.type_name()))),
    }
}

/// `c[i]` where the elements are known to be ints.
#[inline]
pub fn index_i64(it: &Interp, c: &Value, i: i64, span: Span) -> R<i64> {
    if let Value::List(items) = c {
        let n = items.len() as i64;
        let j = if i < 0 { i + n } else { i };
        if j >= 0 && j < n {
            if let Value::Int(x) = &items[j as usize] {
                return Ok(*x);
            }
        }
    }
    it.index(c, &Value::Int(i), span).map(|v| v.as_int())
}

/// `c[i]` where the elements are known to be floats.
#[inline]
pub fn index_f64(it: &Interp, c: &Value, i: i64, span: Span) -> R<f64> {
    if let Value::List(items) = c {
        let n = items.len() as i64;
        let j = if i < 0 { i + n } else { i };
        if j >= 0 && j < n {
            if let Value::Float(x) = &items[j as usize] {
                return Ok(*x);
            }
        }
    }
    it.index(c, &Value::Int(i), span).map(|v| v.as_float())
}

/// `target[i] = v` with an integer index.
#[inline]
pub fn list_set(it: &Interp, target: &mut Value, i: i64, v: Value, span: Span) -> R<()> {
    if let Value::List(items) = target {
        let n = items.len() as i64;
        let j = if i < 0 { i + n } else { i };
        if j >= 0 && j < n {
            Arc::make_mut(items)[j as usize] = v;
            return Ok(());
        }
    }
    it.store_index(target, Value::Int(i), v, span)
}

/// `target.append(x)`
#[inline]
pub fn list_append(it: &Interp, target: &mut Value, x: Value, span: Span) -> R<()> {
    if let Value::List(items) = target {
        Arc::make_mut(items).push(x);
        return Ok(());
    }
    it.call_builtin_mut(B::ListAppend, target, vec![x], span).map(|_| ())
}

/// Implicit `int -> float` conversion on a value whose static type is not known here.
#[inline]
pub fn to_float(v: Value) -> Value {
    match v {
        Value::Int(i) => Value::Float(i as f64),
        other => other,
    }
}

pub fn variant(enum_id: u32, variant: u32, fields: Vec<Value>) -> Value {
    Value::Enum(Arc::new(EnumVal { enum_id, variant, fields }))
}

pub fn set(items: Vec<Value>) -> Value {
    Value::set(Dict::from_keys(items))
}

pub fn dict(pairs: Vec<(Value, Value)>) -> Value {
    Value::dict(Dict::from_pairs(pairs))
}

// ----------------------------------------------------------------- places

/// One step of an assignable location (`a.field`, `a[key]`).
#[derive(Clone, Copy)]
pub enum PStep {
    Field(u32),
    Index(Span),
}

/// Follow `steps` from `root`; `keys[i]` is the evaluated index of step `i`.
pub fn nav<'v>(it: &Interp, root: &'v mut Value, steps: &[PStep], keys: &[Value]) -> R<&'v mut Value> {
    let mut cur = root;
    for (i, step) in steps.iter().enumerate() {
        cur = match step {
            PStep::Field(f) => it.nav_field(cur, *f)?,
            PStep::Index(span) => it.nav_index(cur, &keys[i], *span)?,
        };
    }
    Ok(cur)
}

/// `root<steps> = v`
pub fn place_store<const N: usize>(it: &Interp, root: &mut Value, steps: &[PStep; N], mut keys: [Value; N], v: Value, span: Span) -> R<()> {
    if N == 0 {
        *root = v;
        return Ok(());
    }
    let parent = nav(it, root, &steps[..N - 1], &keys[..N - 1])?;
    match steps[N - 1] {
        PStep::Field(f) => it.store_field(parent, f, v, span),
        PStep::Index(_) => {
            let key = std::mem::take(&mut keys[N - 1]);
            it.store_index(parent, key, v, span)
        }
    }
}

/// Move the value out of a location (for a `mut` argument).
pub fn place_take(it: &Interp, root: &mut Value, steps: &[PStep], keys: &[Value]) -> R<Value> {
    Ok(std::mem::take(nav(it, root, steps, keys)?))
}

/// Move a value back into a location.
pub fn place_put(it: &Interp, root: &mut Value, steps: &[PStep], keys: &[Value], v: Value) -> R<()> {
    *nav(it, root, steps, keys)? = v;
    Ok(())
}

/// Run `f` on a module-level variable, in place.
pub fn with_global<T>(it: &Interp, g: u32, f: impl FnOnce(&mut Value) -> R<T>) -> R<T> {
    let mut globals = it.rt.globals.write().unwrap();
    f(&mut globals[g as usize])
}

/// `for x in mut xs`: move element `i` out of the list ...
pub fn elem_take(list: &mut Value, i: usize) -> Option<Value> {
    match list {
        Value::List(v) if i < v.len() => Some(std::mem::take(&mut Arc::make_mut(v)[i])),
        _ => None,
    }
}

/// ... and back in after the body ran.
pub fn elem_put(list: &mut Value, i: usize, x: Value) {
    if let Value::List(v) = list {
        if i < v.len() {
            Arc::make_mut(v)[i] = x;
        }
    }
}

/// How the body of a `for x in mut xs` loop ended.
pub enum Flow<T> {
    Next,
    Break,
    Return(T),
}

// --------------------------------------------------------- `?` and tasks

/// `value?` on a `Result`: the payload, or the `Err` to return.
#[inline]
pub fn try_result(v: Value) -> Result<Value, Value> {
    match v {
        Value::Ok(x) => Ok(Arc::try_unwrap(x).unwrap_or_else(|shared| (*shared).clone())),
        Value::Err(e) => Err(Value::Err(e)),
        other => Ok(other),
    }
}

/// `value?` on an optional: the value, or the `None` to return.
#[inline]
pub fn try_option(v: Value) -> Result<Value, Value> {
    match v {
        Value::None => Err(Value::None),
        other => Ok(other),
    }
}

pub fn spawn_call(it: &Interp, fid: u32, args: Vec<Value>, span: Span) -> Value {
    it.spawn_task(move |it| Ok(it.call(fid, args, &[], span)?.0))
}

pub fn spawn_value(it: &Interp, f: Value, args: Vec<Value>, span: Span) -> Value {
    it.spawn_task(move |it| it.call_value(&f, args, span))
}

pub fn spawn_goal(it: &Interp, gid: u32, args: Vec<Value>, span: Span) -> Value {
    it.spawn_task(move |it| crate::goal::call_goal(it, gid as usize, args, span))
}

pub fn spawn_builtin(it: &Interp, b: B, args: Vec<Value>, span: Span) -> Value {
    it.spawn_task(move |it| {
        let mut args = args;
        it.call_builtin(b, &mut args, span)
    })
}

/// `spawn <not a call>`: an already finished task.
pub fn task_done(v: Value) -> Value {
    Value::Task(Arc::new(TaskCell { state: Mutex::new(Some(TaskState::Done(Ok(v)))) }))
}
