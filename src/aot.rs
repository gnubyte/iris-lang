//! Ahead-of-time compilation: Core IR -> Rust source -> machine code.
//!
//! `iris build --aot` turns every function of a checked program into a Rust
//! function and lets `rustc` produce the machine code — the way Nim uses a C
//! compiler. The trusted base stays what it already was (the Rust compiler
//! and standard library); nothing is downloaded.
//!
//! What the generated code looks like:
//!
//! * Every Iris function becomes `iris_fn_<id>` with *typed* parameters and
//!   locals: `int`, `float` and `bool` live in machine registers as `i64`,
//!   `f64` and `bool`; everything else is a reference-counted `Value`.
//! * Calls between compiled functions are direct Rust calls.
//! * Integer arithmetic is checked (overflow traps, as in the interpreter);
//!   every operation that can fail calls the very helper the interpreter
//!   uses, so messages and source positions are identical.
//! * `iris_wrap_<id>` adapts a compiled function to the interpreter's calling
//!   convention, so closures, tasks, goals and any function left interpreted
//!   can call compiled code and vice versa.
//!
//! The static type information comes from the checker (`Function::slot_types`).
//! When a type is not known precisely here, the code falls back to the dynamic
//! `Value` representation, which is always correct, only slower.

use crate::ast::{BinOp, CmpOp};
use crate::diag::Span;
use crate::ir::*;
use crate::types::Type;
use crate::value::Value;
use std::collections::{HashMap, HashSet};

type G<T> = Result<T, String>;

/// How a value is represented in generated code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rp {
    I,
    F,
    B,
    V,
}

fn rp_of(t: &Type) -> Rp {
    match t {
        Type::Int => Rp::I,
        Type::Float => Rp::F,
        Type::Bool => Rp::B,
        _ => Rp::V,
    }
}

fn rust_ty(r: Rp) -> &'static str {
    match r {
        Rp::I => "i64",
        Rp::F => "f64",
        Rp::B => "bool",
        Rp::V => "Value",
    }
}

fn default_of(r: Rp) -> &'static str {
    match r {
        Rp::I => "0i64",
        Rp::F => "0.0f64",
        Rp::B => "false",
        Rp::V => "Value::None",
    }
}

fn type_of_rp(r: Rp) -> Type {
    match r {
        Rp::I => Type::Int,
        Rp::F => Type::Float,
        Rp::B => Type::Bool,
        Rp::V => Type::Unknown,
    }
}

/// A generated expression: Rust code, its representation, and the static Iris
/// type when it is known. `refc` is an equivalent expression of type `&Value`
/// that avoids a reference-count round trip (a local, a constant, a field).
struct Val {
    code: String,
    rp: Rp,
    ty: Type,
    refc: Option<String>,
}

impl Val {
    fn v(code: String, ty: Type) -> Val {
        Val { code, rp: Rp::V, ty, refc: None }
    }
    fn typed(code: String, rp: Rp) -> Val {
        Val { code, rp, ty: type_of_rp(rp), refc: None }
    }
}

fn conv(v: Val, to: Rp) -> String {
    use Rp::*;
    if v.rp == to {
        return v.code;
    }
    let src = match (&v.refc, v.rp) {
        (Some(r), V) => r.clone(),
        _ => v.code,
    };
    match (v.rp, to) {
        (I, V) => format!("Value::Int({})", src),
        (F, V) => format!("Value::Float({})", src),
        (B, V) => format!("Value::Bool({})", src),
        (V, I) => format!("({}).as_int()", src),
        (V, F) => format!("({}).as_float()", src),
        (V, B) => format!("({}).as_bool()", src),
        (I, F) => format!("(({}) as f64)", src),
        (F, I) => format!("(({}) as i64)", src),
        (B, I) => format!("(({}) as i64)", src),
        (I, B) => format!("(({}) != 0)", src),
        (F, B) => format!("(({}) != 0.0)", src),
        (B, F) => format!("(({}) as i64 as f64)", src),
        _ => src,
    }
}

/// A borrowed `&Value` form of a generated expression.
fn rf(v: Val) -> String {
    match v.refc {
        Some(r) => r,
        None => format!("&({})", conv(v, Rp::V)),
    }
}

fn sp(s: Span) -> String {
    format!("S({},{},{})", s.file, s.lo, s.hi)
}

fn int_lit(i: i64) -> String {
    if i == i64::MIN {
        "i64::MIN".to_string()
    } else if i < 0 {
        format!("({}i64)", i)
    } else {
        format!("{}i64", i)
    }
}

fn float_lit(f: f64) -> String {
    if f.is_nan() {
        "f64::NAN".to_string()
    } else if f.is_infinite() {
        if f > 0.0 { "f64::INFINITY".to_string() } else { "f64::NEG_INFINITY".to_string() }
    } else {
        format!("f64::from_bits(0x{:016x}u64)", f.to_bits())
    }
}

/// Rust expression that rebuilds a constant value.
fn value_expr(v: &Value) -> G<String> {
    let list = |xs: &[Value]| -> G<String> { Ok(xs.iter().map(value_expr).collect::<G<Vec<String>>>()?.join(", ")) };
    Ok(match v {
        Value::None => "Value::None".to_string(),
        Value::Bool(b) => format!("Value::Bool({})", b),
        Value::Int(i) => format!("Value::Int({})", int_lit(*i)),
        Value::Float(f) => format!("Value::Float({})", float_lit(*f)),
        Value::Str(s) => format!("Value::str({:?})", &**s),
        Value::List(xs) => format!("Value::list(vec![{}])", list(xs)?),
        Value::Tuple(xs) => format!("Value::tuple(vec![{}])", list(xs)?),
        Value::Set(d) => {
            let keys: Vec<Value> = d.keys().cloned().collect();
            format!("n::set(vec![{}])", list(&keys)?)
        }
        Value::Dict(d) => {
            let mut pairs = Vec::new();
            for (k, val) in d.iter() {
                pairs.push(format!("({}, {})", value_expr(k)?, value_expr(val)?));
            }
            format!("n::dict(vec![{}])", pairs.join(", "))
        }
        Value::Obj(o) => format!("Value::obj({}, vec![{}])", o.class, list(&o.fields)?),
        Value::Enum(e) => format!("n::variant({}, {}, vec![{}])", e.enum_id, e.variant, list(&e.fields)?),
        Value::Ok(x) => format!("Value::ok({})", value_expr(x)?),
        Value::Err(x) => format!("Value::err({})", value_expr(x)?),
        Value::Func(_) | Value::Task(_) => return Err("a function or task constant".to_string()),
    })
}

/// Rust expression that rebuilds a static type.
fn type_expr(t: &Type) -> String {
    let many = |xs: &[Type]| xs.iter().map(type_expr).collect::<Vec<_>>().join(", ");
    match t {
        Type::Int => "Type::Int".to_string(),
        Type::Float => "Type::Float".to_string(),
        Type::Bool => "Type::Bool".to_string(),
        Type::Str => "Type::Str".to_string(),
        Type::NoneT => "Type::NoneT".to_string(),
        Type::Never => "Type::Never".to_string(),
        Type::Unknown => "Type::Unknown".to_string(),
        Type::Json => "Type::Json".to_string(),
        Type::List(x) => format!("Type::List(Arc::new({}))", type_expr(x)),
        Type::Set(x) => format!("Type::Set(Arc::new({}))", type_expr(x)),
        Type::Option(x) => format!("Type::Option(Arc::new({}))", type_expr(x)),
        Type::Result(x) => format!("Type::Result(Arc::new({}))", type_expr(x)),
        Type::Task(x) => format!("Type::Task(Arc::new({}))", type_expr(x)),
        Type::Dict(k, v) => format!("Type::Dict(Arc::new({}), Arc::new({}))", type_expr(k), type_expr(v)),
        Type::Tuple(xs) => format!("Type::Tuple(Arc::new(vec![{}]))", many(xs)),
        Type::Fn(ps, r) => format!("Type::Fn(Arc::new(vec![{}]), Arc::new({}))", many(ps), type_expr(r)),
        Type::Class(c, args) => format!("Type::Class({}, Arc::new(vec![{}]))", c, many(args)),
        Type::Enum(e, args) => format!("Type::Enum({}, Arc::new(vec![{}]))", e, many(args)),
        Type::Var(v) => format!("Type::Var({})", v),
        Type::Param(p) => format!("Type::Param({})", p),
        Type::Iface(i) => format!("Type::Iface({})", i),
    }
}

/// Whether evaluating `e` can assign to a local of the enclosing function.
/// (A borrowed operand must not be held across such an expression.)
fn mutates(e: &CExpr) -> bool {
    let any = |xs: &[CExpr]| xs.iter().any(mutates);
    match e {
        CExpr::Tee(..) | CExpr::Comp(_) | CExpr::CallBuiltinMut(..) => true,
        CExpr::Call(_, args, wbs, _) | CExpr::CallMethod(_, _, args, wbs, _) => !wbs.is_empty() || any(args),
        CExpr::Const(_) | CExpr::Local(_) | CExpr::Global(_) => false,
        CExpr::Bin(_, a, b, _) | CExpr::Cmp(_, a, b) | CExpr::In(a, b, _) | CExpr::And(a, b) | CExpr::Or(a, b) | CExpr::OrElse(a, b) | CExpr::Coalesce(a, b) | CExpr::Index(a, b, _) => {
            mutates(a) || mutates(b)
        }
        CExpr::Neg(a, _)
        | CExpr::Invert(a)
        | CExpr::Not(a)
        | CExpr::Truthy(a)
        | CExpr::Field(a, _)
        | CExpr::MkOk(a)
        | CExpr::MkErr(a)
        | CExpr::Try(a, _)
        | CExpr::ToFloat(a)
        | CExpr::Decode(a, _, _)
        | CExpr::Spawn(a, _)
        | CExpr::Await(a, _) => mutates(a),
        CExpr::IfExp(c, a, b) => mutates(c) || mutates(a) || mutates(b),
        CExpr::CallBuiltin(_, args, _) | CExpr::CallGoal(_, args, _) | CExpr::Closure(_, args) | CExpr::New(_, args) | CExpr::Variant(_, _, args) | CExpr::List(args) | CExpr::Tuple(args) | CExpr::Set(args) => {
            any(args)
        }
        CExpr::CallValue(f, args, _) => mutates(f) || any(args),
        CExpr::Slice(o, a, b, c, _) => mutates(o) || [a, b, c].iter().any(|x| x.as_ref().map(|e| mutates(e)).unwrap_or(false)),
        CExpr::Dict(pairs) => pairs.iter().any(|(k, v)| mutates(k) || mutates(v)),
        CExpr::FStr(parts) => parts.iter().any(|p| matches!(p, FPartC::Expr(e, _, _) if mutates(e))),
    }
}

fn line(out: &mut String, ind: usize, text: &str) {
    for _ in 0..ind {
        out.push_str("    ");
    }
    out.push_str(text);
    out.push('\n');
}

/// The result of translating a program.
pub struct Generated {
    pub source: String,
    /// Functions translated to Rust.
    pub compiled: usize,
    /// Functions that have a body at all.
    pub total: usize,
    /// Functions left to the interpreter: (name, reason).
    pub skipped: Vec<(String, String)>,
}

struct Gen<'p> {
    prog: &'p Program,
    /// Functions with a compiled body that other compiled code may call directly.
    direct: HashSet<u32>,
    consts: Vec<String>,
    const_ids: HashMap<String, usize>,
    builtin_ret: HashMap<B, Type>,
}

enum LoopCtx {
    /// An ordinary Rust loop with this label.
    Plain(String),
    /// The body block of a `for x in mut xs` loop: leaving it must write the element back.
    MutBody(String),
}

struct Fx<'g, 'p> {
    g: &'g mut Gen<'p>,
    slots: Vec<Rp>,
    slot_ty: Vec<Type>,
    /// The slot is a `mut` parameter, held as `&mut T`.
    is_ref: Vec<bool>,
    ret: Rp,
    counter: u32,
    loops: Vec<LoopCtx>,
    /// Labels of the enclosing `for x in mut` body blocks; a `return` leaves through the innermost.
    rets: Vec<String>,
}

/// Translate a checked program. `fingerprint` identifies its sources (see `native::fingerprint`).
pub fn generate(prog: &Program, fingerprint: u64) -> Generated {
    let candidates: Vec<u32> = (0..prog.fns.len() as u32).filter(|&i| prog.fns[i as usize].builtin.is_none() && !prog.fns[i as usize].body.is_empty()).collect();
    let mut chosen: HashSet<u32> = candidates.iter().copied().collect();
    let mut skipped: Vec<(String, String)> = Vec::new();
    loop {
        let direct: HashSet<u32> = chosen.iter().copied().filter(|&i| prog.fns[i as usize].capture_slots.is_empty()).collect();
        let mut g = Gen::new(prog, direct);
        let mut bodies: Vec<(u32, String)> = Vec::new();
        let mut failed: Vec<(u32, String)> = Vec::new();
        for &fid in &candidates {
            if !chosen.contains(&fid) {
                continue;
            }
            match g.function(fid) {
                Ok(code) => bodies.push((fid, code)),
                Err(why) => failed.push((fid, why)),
            }
        }
        if failed.is_empty() {
            let source = g.assemble(&bodies, fingerprint);
            return Generated { source, compiled: bodies.len(), total: candidates.len(), skipped };
        }
        // A function that could not be translated stays interpreted; callers
        // must then reach it through the dispatcher, so translate again.
        for (fid, why) in failed {
            chosen.remove(&fid);
            skipped.push((prog.fns[fid as usize].name.clone(), why));
        }
    }
}

impl<'p> Gen<'p> {
    fn new(prog: &'p Program, direct: HashSet<u32>) -> Gen<'p> {
        let mut builtin_ret = HashMap::new();
        for f in &prog.fns {
            if let Some(b) = f.builtin {
                if matches!(f.ret, Type::Int | Type::Float | Type::Bool | Type::Str) {
                    builtin_ret.insert(b, f.ret.clone());
                }
            }
        }
        for b in [B::Len, B::Ord, B::FloatToInt, B::BoolToInt] {
            builtin_ret.insert(b, Type::Int);
        }
        for b in [B::Truth, B::Any, B::All] {
            builtin_ret.insert(b, Type::Bool);
        }
        for b in [B::ToStr, B::Repr] {
            builtin_ret.insert(b, Type::Str);
        }
        Gen { prog, direct, consts: Vec::new(), const_ids: HashMap::new(), builtin_ret }
    }

    fn intern(&mut self, init: String) -> usize {
        if let Some(&i) = self.const_ids.get(&init) {
            return i;
        }
        let i = self.consts.len();
        self.const_ids.insert(init.clone(), i);
        self.consts.push(init);
        i
    }

    fn function(&mut self, fid: u32) -> G<String> {
        let prog = self.prog;
        let f = &prog.fns[fid as usize];
        let np = f.params.len();
        let nslots = (f.nslots as usize).max(np);
        let mut slot_ty: Vec<Type> = (0..nslots).map(|i| f.slot_types.get(i).cloned().unwrap_or(Type::Unknown)).collect();
        for (i, p) in f.params.iter().enumerate() {
            slot_ty[i] = p.ty.clone();
        }
        let slots: Vec<Rp> = slot_ty.iter().map(rp_of).collect();
        let mut is_ref = vec![false; nslots];
        for (i, p) in f.params.iter().enumerate() {
            is_ref[i] = p.is_mut;
        }
        let ret = rp_of(&f.ret);
        let has_caps = !f.capture_slots.is_empty();
        let mut fx = Fx { g: self, slots: slots.clone(), slot_ty: slot_ty.clone(), is_ref, ret, counter: 0, loops: Vec::new(), rets: Vec::new() };
        let mut body = String::new();
        fx.block(&f.body, &mut body, 1)?;

        let mut out = String::new();
        let shown: String = f.name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        line(&mut out, 0, &format!("// {}", shown));
        let mut params: Vec<String> = vec!["it: &Interp".to_string()];
        for (i, p) in f.params.iter().enumerate() {
            if p.is_mut {
                params.push(format!("s{}: &mut {}", i, rust_ty(slots[i])));
            } else {
                params.push(format!("mut s{}: {}", i, rust_ty(slots[i])));
            }
        }
        if has_caps {
            params.push("caps: &[Value]".to_string());
        }
        line(&mut out, 0, &format!("fn iris_fn_{}({}) -> R<{}> {{", fid, params.join(", "), rust_ty(ret)));
        for s in np..nslots {
            let init = match f.capture_slots.iter().position(|c| *c as usize == s) {
                Some(ci) => conv(Val::v(format!("n::cap(caps, {})", ci), Type::Unknown), slots[s]),
                None => default_of(slots[s]).to_string(),
            };
            line(&mut out, 1, &format!("let mut s{}: {} = {};", s, rust_ty(slots[s]), init));
        }
        out.push_str(&body);
        line(&mut out, 1, &format!("Ok({})", default_of(ret)));
        line(&mut out, 0, "}");

        // The adapter the interpreter's dispatcher calls.
        line(&mut out, 0, &format!("fn iris_wrap_{}(it: &Interp, mut a: Vec<Value>, caps: &[Value]) -> R<(Value, Vec<Value>)> {{", fid));
        if np > 0 {
            line(&mut out, 1, &format!("if a.len() < {} {{ a.resize({}, Value::None); }}", np, np));
        }
        let mut args: Vec<String> = vec!["it".to_string()];
        let mut back = String::new();
        for (i, p) in f.params.iter().enumerate() {
            let taken = if slots[i] == Rp::V { format!("std::mem::take(&mut a[{}])", i) } else { conv(Val::v(format!("a[{}]", i), Type::Unknown), slots[i]) };
            if p.is_mut {
                line(&mut out, 1, &format!("let mut p{}: {} = {};", i, rust_ty(slots[i]), taken));
                args.push(format!("&mut p{}", i));
                back.push_str(&format!("a[{}] = {}; ", i, conv(Val { code: format!("p{}", i), rp: slots[i], ty: Type::Unknown, refc: None }, Rp::V)));
            } else {
                line(&mut out, 1, &format!("let p{}: {} = {};", i, rust_ty(slots[i]), taken));
                args.push(format!("p{}", i));
            }
        }
        if has_caps {
            args.push("caps".to_string());
        }
        line(&mut out, 1, &format!("let r = iris_fn_{}({});", fid, args.join(", ")));
        if !back.is_empty() {
            line(&mut out, 1, back.trim_end());
        }
        line(&mut out, 1, &format!("Ok(({}, a))", conv(Val { code: "r?".to_string(), rp: ret, ty: Type::Unknown, refc: None }, Rp::V)));
        line(&mut out, 0, "}");
        Ok(out)
    }

    fn assemble(&self, bodies: &[(u32, String)], fingerprint: u64) -> String {
        let mut out = String::new();
        out.push_str("// Generated by `iris build --aot`. Do not edit: build again instead.\n");
        out.push_str("#![allow(warnings)]\n");
        out.push_str("use iris_rt::native as n;\n");
        out.push_str("use iris_rt::native::{Arc, BinOp, CmpOp, FmtSpec, Interp, OnceLock, PStep, Span, Type, Value, B, R};\n\n");
        out.push_str("const fn S(file: u16, lo: u32, hi: u32) -> Span {\n    Span { file, lo, hi }\n}\n\n");
        for (i, init) in self.consts.iter().enumerate() {
            out.push_str(&format!("static IRIS_K{}: OnceLock<Value> = OnceLock::new();\n#[inline]\nfn iris_k{}() -> &'static Value {{\n    IRIS_K{}.get_or_init(|| {})\n}}\n", i, i, i, init));
        }
        out.push('\n');
        for (_, code) in bodies {
            out.push_str(code);
            out.push('\n');
        }
        out.push_str("static TABLE: &[(u32, n::NativeFn)] = &[\n");
        for (fid, _) in bodies {
            out.push_str(&format!("    ({}, iris_wrap_{} as n::NativeFn),\n", fid, fid));
        }
        out.push_str("];\n\n");
        out.push_str("static BUNDLE: &str = include_str!(\"bundle.json\");\n\n");
        out.push_str(&format!("fn main() {{\n    n::main(BUNDLE, 0x{:016x}u64, TABLE)\n}}\n", fingerprint));
        out
    }
}

impl<'g, 'p> Fx<'g, 'p> {
    fn fresh(&mut self) -> String {
        self.counter += 1;
        format!("t{}", self.counter)
    }

    fn label(&mut self) -> String {
        self.counter += 1;
        format!("l{}", self.counter)
    }

    fn slot(&self, s: u32) -> String {
        if self.is_ref[s as usize] {
            format!("(*s{})", s)
        } else {
            format!("s{}", s)
        }
    }

    /// The code that returns `code` (already in the function's return representation).
    fn ret_expr(&self, code: &str) -> String {
        match self.rets.last() {
            None => format!("return Ok({})", code),
            Some(l) => format!("break '{} n::Flow::Return({})", l, code),
        }
    }

    fn expr_as(&mut self, e: &CExpr, rp: Rp) -> G<String> {
        Ok(conv(self.expr(e)?, rp))
    }

    fn expr_ref(&mut self, e: &CExpr) -> G<String> {
        Ok(rf(self.expr(e)?))
    }

    /// Generate operands in evaluation order. An operand may stay a borrow
    /// only if nothing evaluated after it can assign to a local.
    fn operands(&mut self, es: &[&CExpr]) -> G<Vec<Val>> {
        let mut out = Vec::with_capacity(es.len());
        for (i, e) in es.iter().enumerate() {
            let mut v = self.expr(e)?;
            if es[i + 1..].iter().any(|x| mutates(x)) {
                v.refc = None;
            }
            out.push(v);
        }
        Ok(out)
    }

    fn args_v(&mut self, args: &[CExpr]) -> G<String> {
        let mut parts = Vec::with_capacity(args.len());
        for a in args {
            parts.push(self.expr_as(a, Rp::V)?);
        }
        Ok(parts.join(", "))
    }

    fn constant(&mut self, v: &Value) -> G<Val> {
        Ok(match v {
            Value::Int(i) => Val::typed(int_lit(*i), Rp::I),
            Value::Float(f) => Val::typed(float_lit(*f), Rp::F),
            Value::Bool(b) => Val::typed(b.to_string(), Rp::B),
            Value::None => Val::v("Value::None".to_string(), Type::NoneT),
            other => {
                let id = self.g.intern(value_expr(other)?);
                let ty = if matches!(other, Value::Str(_)) { Type::Str } else { Type::Unknown };
                Val { code: format!("iris_k{}().clone()", id), rp: Rp::V, ty, refc: Some(format!("iris_k{}()", id)) }
            }
        })
    }

    // ------------------------------------------------------- expressions

    fn expr(&mut self, e: &CExpr) -> G<Val> {
        Ok(match e {
            CExpr::Const(v) => self.constant(v)?,
            CExpr::Local(s) => {
                let rp = self.slots[*s as usize];
                let name = self.slot(*s);
                let ty = self.slot_ty[*s as usize].clone();
                if rp == Rp::V {
                    Val { code: format!("{}.clone()", name), rp, ty, refc: Some(format!("&{}", name)) }
                } else {
                    Val { code: name, rp, ty, refc: None }
                }
            }
            CExpr::Global(g) => {
                let ty = self.g.prog.global_types.get(*g as usize).cloned().unwrap_or(Type::Unknown);
                Val::v(format!("it.global({})", g), ty)
            }
            CExpr::Tee(s, inner) => {
                let rp = self.slots[*s as usize];
                let code = self.expr_as(inner, rp)?;
                let slot = self.slot(*s);
                let ty = self.slot_ty[*s as usize].clone();
                let t = self.fresh();
                if rp == Rp::V {
                    Val::v(format!("{{ let {t} = {code}; {slot} = {t}.clone(); {t} }}", t = t, code = code, slot = slot), ty)
                } else {
                    Val { code: format!("{{ let {t} = {code}; {slot} = {t}; {t} }}", t = t, code = code, slot = slot), rp, ty, refc: None }
                }
            }
            CExpr::Bin(op, a, b, span) => self.binary(*op, a, b, *span)?,
            CExpr::Neg(a, span) => {
                let v = self.expr(a)?;
                match v.ty {
                    Type::Int => Val::typed(format!("n::ineg(it, {}, {})?", conv(v, Rp::I), sp(*span)), Rp::I),
                    Type::Float => Val::typed(format!("(-{})", conv(v, Rp::F)), Rp::F),
                    _ => {
                        let ty = v.ty.clone();
                        Val::v(format!("it.neg({}, {})?", conv(v, Rp::V), sp(*span)), ty)
                    }
                }
            }
            CExpr::Invert(a) => Val::typed(format!("(!{})", self.expr_as(a, Rp::I)?), Rp::I),
            CExpr::Cmp(op, a, b) => self.compare(*op, a, b)?,
            CExpr::In(item, container, negated) => {
                let mut vs = self.operands(&[item, container])?;
                let c = rf(vs.pop().unwrap());
                let i = rf(vs.pop().unwrap());
                Val::typed(format!("(n::is_in({}, {}) != {})", i, c, negated), Rp::B)
            }
            CExpr::And(a, b) => Val::typed(format!("({} && {})", self.expr_as(a, Rp::B)?, self.expr_as(b, Rp::B)?), Rp::B),
            CExpr::Or(a, b) => Val::typed(format!("({} || {})", self.expr_as(a, Rp::B)?, self.expr_as(b, Rp::B)?), Rp::B),
            CExpr::Not(a) => Val::typed(format!("(!{})", self.expr_as(a, Rp::B)?), Rp::B),
            CExpr::Truthy(a) => {
                let v = self.expr(a)?;
                let code = match v.rp {
                    Rp::B => v.code,
                    Rp::I => format!("(({}) != 0)", v.code),
                    Rp::F => format!("(({}) != 0.0)", v.code),
                    Rp::V => format!("({}).truthy()", rf(v)),
                };
                Val::typed(code, Rp::B)
            }
            CExpr::OrElse(a, b) => {
                let x = self.expr(a)?;
                let y = self.expr(b)?;
                let ty = if x.ty == y.ty { x.ty.clone() } else { Type::Unknown };
                let t = self.fresh();
                Val::v(format!("{{ let {t} = {}; if {t}.truthy() {{ {t} }} else {{ {} }} }}", conv(x, Rp::V), conv(y, Rp::V), t = t), ty)
            }
            CExpr::Coalesce(a, b) => {
                let x = self.expr(a)?;
                let y = self.expr(b)?;
                let ty = match &x.ty {
                    Type::Option(inner) if **inner == y.ty => y.ty.clone(),
                    other if *other == y.ty => y.ty.clone(),
                    _ => Type::Unknown,
                };
                let t = self.fresh();
                Val::v(format!("{{ let {t} = {}; if {t}.is_none() {{ {} }} else {{ {t} }} }}", conv(x, Rp::V), conv(y, Rp::V), t = t), ty)
            }
            CExpr::IfExp(c, a, b) => {
                let cc = self.expr_as(c, Rp::B)?;
                let x = self.expr(a)?;
                let y = self.expr(b)?;
                let ty = if x.ty == y.ty { x.ty.clone() } else { Type::Unknown };
                let rp = if x.rp == y.rp { x.rp } else { Rp::V };
                Val { code: format!("(if {} {{ {} }} else {{ {} }})", cc, conv(x, rp), conv(y, rp)), rp, ty, refc: None }
            }
            CExpr::Call(fid, args, wbs, span) => self.call(*fid, args, wbs, *span)?,
            CExpr::CallMethod(iid, mi, args, wbs, span) => self.call_method(*iid, *mi, args, wbs, *span)?,
            CExpr::CallBuiltin(b, args, span) => self.builtin(*b, args, *span)?,
            CExpr::CallBuiltinMut(b, place, args, span) => self.builtin_mut(*b, place, args, *span)?,
            CExpr::CallValue(f, args, span) => {
                let fv = self.expr(f)?;
                let ret_ty = match &fv.ty {
                    Type::Fn(_, r) => (**r).clone(),
                    _ => Type::Unknown,
                };
                let fcode = conv(fv, Rp::V);
                let argv = self.args_v(args)?;
                let t = self.fresh();
                let a = self.fresh();
                Val::v(format!("{{ let {t} = {fcode}; let {a} = vec![{argv}]; it.call_value(&{t}, {a}, {sp})? }}", t = t, a = a, fcode = fcode, argv = argv, sp = sp(*span)), ret_ty)
            }
            CExpr::CallGoal(gid, args, span) => Val::v(format!("n::call_goal(it, {}, vec![{}], {})?", gid, self.args_v(args)?, sp(*span)), Type::Unknown),
            CExpr::Closure(fid, caps) => Val::v(format!("n::closure({}, vec![{}])", fid, self.args_v(caps)?), Type::Unknown),
            // The IR does not record the type arguments of a generic class here; fields typed by a
            // type parameter then stay boxed, which is always correct.
            CExpr::New(cid, args) => Val::v(format!("Value::obj({}, vec![{}])", cid, self.args_v(args)?), Type::class(*cid)),
            CExpr::Variant(eid, vi, args) => Val::v(format!("n::variant({}, {}, vec![{}])", eid, vi, self.args_v(args)?), Type::enumeration(*eid)),
            CExpr::Field(o, i) => {
                let ov = self.expr(o)?;
                let fty = match &ov.ty {
                    Type::Class(cid, targs) => self.g.prog.meta.classes.get(*cid as usize).and_then(|c| c.fields.get(*i as usize)).map(|f| f.ty.subst(targs)).unwrap_or(Type::Unknown),
                    _ => Type::Unknown,
                };
                let r = format!("n::field({}, {})", rf(ov), i);
                match rp_of(&fty) {
                    Rp::V => Val { code: format!("{}.clone()", r), rp: Rp::V, ty: fty, refc: Some(r) },
                    rp => Val { code: conv(Val::v(r, Type::Unknown), rp), rp, ty: fty, refc: None },
                }
            }
            CExpr::Index(o, k, span) => {
                let mut vs = self.operands(&[o, k])?;
                let key = vs.pop().unwrap();
                let c = vs.pop().unwrap();
                let elem = match &c.ty {
                    Type::List(t) => (**t).clone(),
                    Type::Dict(_, v) => (**v).clone(),
                    Type::Str => Type::Str,
                    Type::Tuple(ts) => match &**k {
                        CExpr::Const(Value::Int(i)) if *i >= 0 => ts.get(*i as usize).cloned().unwrap_or(Type::Unknown),
                        _ => Type::Unknown,
                    },
                    _ => Type::Unknown,
                };
                if key.ty == Type::Int {
                    let is_list = matches!(c.ty, Type::List(_));
                    let (cr, kc) = (rf(c), conv(key, Rp::I));
                    match (is_list, &elem) {
                        (true, Type::Int) => Val::typed(format!("n::index_i64(it, {}, {}, {})?", cr, kc, sp(*span)), Rp::I),
                        (true, Type::Float) => Val::typed(format!("n::index_f64(it, {}, {}, {})?", cr, kc, sp(*span)), Rp::F),
                        // An element of a list can be borrowed in place (`xs[i].field` copies nothing).
                        (true, _) => Val {
                            code: format!("n::index_int(it, {}, {}, {})?", cr, kc, sp(*span)),
                            rp: Rp::V,
                            ty: elem,
                            refc: Some(format!("n::index_ref(it, {}, {}, {})?", cr, kc, sp(*span))),
                        },
                        _ => Val::v(format!("n::index_int(it, {}, {}, {})?", cr, kc, sp(*span)), elem),
                    }
                } else {
                    Val::v(format!("it.index({}, {}, {})?", rf(c), rf(key), sp(*span)), elem)
                }
            }
            CExpr::Slice(o, a, b, c, span) => {
                let mut es: Vec<&CExpr> = vec![o];
                for x in [a, b, c] {
                    if let Some(e) = x {
                        es.push(e);
                    }
                }
                let mut vs = self.operands(&es)?.into_iter();
                let base = vs.next().unwrap();
                let ty = match &base.ty {
                    Type::List(_) | Type::Str => base.ty.clone(),
                    _ => Type::Unknown,
                };
                let base = rf(base);
                let mut bound = |x: &Option<Box<CExpr>>| -> String {
                    match x {
                        Some(_) => format!("Some({})", conv(vs.next().unwrap(), Rp::I)),
                        None => "None".to_string(),
                    }
                };
                let (lo, hi, step) = (bound(a), bound(b), bound(c));
                Val::v(format!("it.slice({}, {}, {}, {}, {})?", base, lo, hi, step, sp(*span)), ty)
            }
            CExpr::List(items) => {
                let mut tys: Vec<Type> = Vec::new();
                let mut parts = Vec::new();
                for x in items {
                    let v = self.expr(x)?;
                    tys.push(v.ty.clone());
                    parts.push(conv(v, Rp::V));
                }
                let ty = match tys.first() {
                    Some(t) if *t != Type::Unknown && tys.iter().all(|x| x == t) => Type::list(t.clone()),
                    _ => Type::Unknown,
                };
                Val::v(format!("Value::list(vec![{}])", parts.join(", ")), ty)
            }
            CExpr::Tuple(items) => Val::v(format!("Value::tuple(vec![{}])", self.args_v(items)?), Type::Unknown),
            CExpr::Set(items) => Val::v(format!("n::set(vec![{}])", self.args_v(items)?), Type::Unknown),
            CExpr::Dict(pairs) => {
                let mut parts = Vec::new();
                for (k, v) in pairs {
                    let kc = self.expr_as(k, Rp::V)?;
                    let vc = self.expr_as(v, Rp::V)?;
                    parts.push(format!("({}, {})", kc, vc));
                }
                Val::v(format!("n::dict(vec![{}])", parts.join(", ")), Type::Unknown)
            }
            CExpr::Comp(c) => self.comprehension(c)?,
            CExpr::FStr(parts) => {
                let o = self.fresh();
                let mut s = format!("{{ let mut {} = String::new(); ", o);
                for p in parts {
                    match p {
                        FPartC::Lit(text) => s.push_str(&format!("{}.push_str({:?}); ", o, text)),
                        FPartC::Expr(e, repr, spec) => {
                            let r = self.expr_ref(e)?;
                            let spec = match spec {
                                Some(f) => format!(
                                    "Some(&FmtSpec {{ fill: {:?}, align: {:?}, sign: {:?}, zero: {}, width: {}, comma: {}, precision: {:?}, ty: {:?} }})",
                                    f.fill, f.align, f.sign, f.zero, f.width, f.comma, f.precision, f.ty
                                ),
                                None => "None".to_string(),
                            };
                            s.push_str(&format!("it.fstr_part(&mut {}, {}, {}, {})?; ", o, r, repr, spec));
                        }
                    }
                }
                s.push_str(&format!("Value::str({}) }}", o));
                Val::v(s, Type::Str)
            }
            CExpr::MkOk(a) => Val::v(format!("Value::ok({})", self.expr_as(a, Rp::V)?), Type::Unknown),
            CExpr::MkErr(a) => Val::v(format!("Value::err({})", self.expr_as(a, Rp::V)?), Type::Unknown),
            CExpr::Try(a, kind) => {
                let v = self.expr(a)?;
                let ty = match (&v.ty, kind) {
                    (Type::Result(t), TryKind::Result) => (**t).clone(),
                    (Type::Option(t), TryKind::Option) => (**t).clone(),
                    _ => Type::Unknown,
                };
                let helper = match kind {
                    TryKind::Result => "n::try_result",
                    TryKind::Option => "n::try_option",
                };
                let code = conv(v, Rp::V);
                let e = self.fresh();
                let x = self.fresh();
                let ret = self.ret_expr(&conv(Val::v(e.clone(), Type::Unknown), self.ret));
                Val::v(format!("(match {}({}) {{ Ok({x}) => {x}, Err({e}) => {{ {ret} }} }})", helper, code, x = x, e = e, ret = ret), ty)
            }
            CExpr::ToFloat(a) => {
                let v = self.expr(a)?;
                match (v.rp, &v.ty) {
                    (Rp::F, _) => v,
                    (Rp::I, _) | (_, Type::Int) | (_, Type::Float) => Val::typed(conv(v, Rp::F), Rp::F),
                    _ => Val::v(format!("n::to_float({})", conv(v, Rp::V)), Type::Unknown),
                }
            }
            CExpr::Decode(text, ty, _) => {
                let r = self.expr_ref(text)?;
                Val::v(format!("it.decode_text({}, &{})", r, type_expr(ty)), Type::Unknown)
            }
            CExpr::Spawn(inner, _) => {
                let code = match &**inner {
                    CExpr::Call(fid, args, _, cspan) => format!("n::spawn_call(it, {}, vec![{}], {})", fid, self.args_v(args)?, sp(*cspan)),
                    CExpr::CallValue(f, args, cspan) => {
                        let fc = self.expr_as(f, Rp::V)?;
                        let argv = self.args_v(args)?;
                        let t = self.fresh();
                        format!("{{ let {t} = {}; n::spawn_value(it, {t}, vec![{}], {}) }}", fc, argv, sp(*cspan), t = t)
                    }
                    CExpr::CallMethod(iid, mi, args, _, cspan) => {
                        let argv = self.args_v(args)?;
                        let (a, f) = (self.fresh(), self.fresh());
                        format!("{{ let {a} = vec![{}]; let {f} = it.method_target({}, {}, &{a}[0], {s})?; n::spawn_call(it, {f}, {a}, {s}) }}", argv, iid, mi, a = a, f = f, s = sp(*cspan))
                    }
                    CExpr::CallGoal(gid, args, cspan) => format!("n::spawn_goal(it, {}, vec![{}], {})", gid, self.args_v(args)?, sp(*cspan)),
                    CExpr::CallBuiltin(b, args, cspan) => format!("n::spawn_builtin(it, B::{:?}, vec![{}], {})", b, self.args_v(args)?, sp(*cspan)),
                    other => format!("n::task_done({})", self.expr_as(other, Rp::V)?),
                };
                Val::v(code, Type::Unknown)
            }
            CExpr::Await(t, span) => {
                let v = self.expr(t)?;
                let ty = match &v.ty {
                    Type::Task(x) => (**x).clone(),
                    Type::List(inner) => match &**inner {
                        Type::Task(x) => Type::list((**x).clone()),
                        _ => Type::Unknown,
                    },
                    _ => Type::Unknown,
                };
                Val::v(format!("it.await_value({}, {})?", rf(v), sp(*span)), ty)
            }
        })
    }

    fn binary(&mut self, op: BinOp, a: &CExpr, b: &CExpr, span: Span) -> G<Val> {
        use BinOp::*;
        let mut vs = self.operands(&[a, b])?;
        let y = vs.pop().unwrap();
        let x = vs.pop().unwrap();
        let s = sp(span);
        let numeric = |t: &Type| matches!(t, Type::Int | Type::Float);
        if x.ty == Type::Int && y.ty == Type::Int {
            let (xa, ya) = (conv(x, Rp::I), conv(y, Rp::I));
            return Ok(match op {
                Add => Val::typed(format!("n::add(it, {}, {}, {})?", xa, ya, s), Rp::I),
                Sub => Val::typed(format!("n::sub(it, {}, {}, {})?", xa, ya, s), Rp::I),
                Mul => Val::typed(format!("n::mul(it, {}, {}, {})?", xa, ya, s), Rp::I),
                FloorDiv => Val::typed(format!("n::floordiv(it, {}, {}, {})?", xa, ya, s), Rp::I),
                Mod => Val::typed(format!("n::imod(it, {}, {}, {})?", xa, ya, s), Rp::I),
                Pow => Val::typed(format!("n::ipow(it, {}, {}, {})?", xa, ya, s), Rp::I),
                Div => Val::typed(format!("n::fdiv(it, ({}) as f64, ({}) as f64, {})?", xa, ya, s), Rp::F),
                BitAnd => Val::typed(format!("({} & {})", xa, ya), Rp::I),
                BitOr => Val::typed(format!("({} | {})", xa, ya), Rp::I),
                BitXor => Val::typed(format!("({} ^ {})", xa, ya), Rp::I),
                Shl => Val::typed(format!("n::shl(it, {}, {}, {})?", xa, ya, s), Rp::I),
                Shr => Val::typed(format!("n::shr(it, {}, {}, {})?", xa, ya, s), Rp::I),
            });
        }
        if numeric(&x.ty) && numeric(&y.ty) && matches!(op, Add | Sub | Mul | Div | FloorDiv | Mod | Pow) {
            let (xa, ya) = (conv(x, Rp::F), conv(y, Rp::F));
            return Ok(Val::typed(
                match op {
                    Add => format!("({} + {})", xa, ya),
                    Sub => format!("({} - {})", xa, ya),
                    Mul => format!("({} * {})", xa, ya),
                    Div => format!("n::fdiv(it, {}, {}, {})?", xa, ya, s),
                    FloorDiv => format!("n::ffloordiv(it, {}, {}, {})?", xa, ya, s),
                    Mod => format!("n::fmod(it, {}, {}, {})?", xa, ya, s),
                    _ => format!("f64::powf({}, {})", xa, ya),
                },
                Rp::F,
            ));
        }
        if x.ty == Type::Bool && y.ty == Type::Bool && matches!(op, BitAnd | BitOr | BitXor) {
            let (xa, ya) = (conv(x, Rp::B), conv(y, Rp::B));
            let sym = match op {
                BitAnd => "&",
                BitOr => "|",
                _ => "^",
            };
            return Ok(Val::typed(format!("({} {} {})", xa, sym, ya), Rp::B));
        }
        let ty = match (op, &x.ty, &y.ty) {
            (Add, Type::Str, Type::Str) => Type::Str,
            (Add, Type::List(p), Type::List(q)) if p == q => x.ty.clone(),
            (Mul, Type::Str, Type::Int) => Type::Str,
            _ => Type::Unknown,
        };
        Ok(Val::v(format!("it.binary(BinOp::{:?}, {}, {}, {})?", op, conv(x, Rp::V), conv(y, Rp::V), s), ty))
    }

    fn compare(&mut self, op: CmpOp, a: &CExpr, b: &CExpr) -> G<Val> {
        use CmpOp::*;
        let mut vs = self.operands(&[a, b])?;
        let y = vs.pop().unwrap();
        let x = vs.pop().unwrap();
        let numeric = |t: &Type| matches!(t, Type::Int | Type::Float);
        let sym = match op {
            Eq | Is => Some("=="),
            Ne | IsNot => Some("!="),
            Lt => Some("<"),
            Le => Some("<="),
            Gt => Some(">"),
            Ge => Some(">="),
            In | NotIn => None,
        };
        if let Some(sym) = sym {
            if (x.ty == Type::Int && y.ty == Type::Int) || (x.ty == Type::Bool && y.ty == Type::Bool) {
                let rp = if x.ty == Type::Int { Rp::I } else { Rp::B };
                return Ok(Val::typed(format!("({} {} {})", conv(x, rp), sym, conv(y, rp)), Rp::B));
            }
            if numeric(&x.ty) && numeric(&y.ty) {
                let (xa, ya) = (conv(x, Rp::F), conv(y, Rp::F));
                return Ok(Val::typed(
                    match op {
                        Eq | Is => format!("n::feq({}, {})", xa, ya),
                        Ne | IsNot => format!("(!n::feq({}, {}))", xa, ya),
                        _ => format!("({} {} {})", xa, sym, ya),
                    },
                    Rp::B,
                ));
            }
        }
        // `x is None` and friends need no comparison call.
        if matches!(op, Eq | Is | Ne | IsNot) && matches!(b, CExpr::Const(Value::None)) && x.rp == Rp::V {
            let neg = if matches!(op, Ne | IsNot) { "!" } else { "" };
            return Ok(Val::typed(format!("({}({}).is_none())", neg, rf(x)), Rp::B));
        }
        Ok(Val::typed(format!("n::cmp(CmpOp::{:?}, {}, {})", op, rf(x), rf(y)), Rp::B))
    }

    fn call(&mut self, fid: u32, args: &[CExpr], wbs: &[(u32, Place)], span: Span) -> G<Val> {
        let prog = self.g.prog;
        let callee = &prog.fns[fid as usize];
        let ret_ty = callee.ret.clone();
        let s = sp(span);
        let is_wb = |i: usize| wbs.iter().any(|(pi, _)| *pi as usize == i);
        if self.g.direct.contains(&fid) && args.len() == callee.params.len() {
            let mut pre = String::new();
            let mut post = String::new();
            let mut argv: Vec<String> = Vec::new();
            for (i, a) in args.iter().enumerate() {
                let p = &callee.params[i];
                let prp = rp_of(&p.ty);
                if is_wb(i) {
                    argv.push(String::new());
                    continue;
                }
                let code = self.expr_as(a, prp)?;
                let t = self.fresh();
                if p.is_mut {
                    pre.push_str(&format!("let mut {}: {} = {}; ", t, rust_ty(prp), code));
                    argv.push(format!("&mut {}", t));
                } else {
                    pre.push_str(&format!("let {}: {} = {}; ", t, rust_ty(prp), code));
                    argv.push(t);
                }
            }
            for (pi, place) in wbs {
                let pi = *pi as usize;
                let prp = rp_of(&callee.params[pi].ty);
                if place.path.is_empty() {
                    if let Root::Local(sl) = place.root {
                        if self.slots[sl as usize] == prp {
                            // The callee works directly on the caller's variable.
                            argv[pi] = format!("&mut {}", self.slot(sl));
                            continue;
                        }
                    }
                }
                let (take, put_a, put_b) = self.take_put(place, &mut pre)?;
                let m = self.fresh();
                pre.push_str(&format!("let mut {}: {} = {}; ", m, rust_ty(prp), conv(Val::v(take, Type::Unknown), prp)));
                argv[pi] = format!("&mut {}", m);
                post.push_str(&format!("{}{}{}", put_a, conv(Val { code: m, rp: prp, ty: Type::Unknown, refc: None }, Rp::V), put_b));
            }
            let call = format!("n::call(it, {}, {}, || iris_fn_{}(it, {}))?", s, fid, fid, argv.join(", "));
            let code = if pre.is_empty() && post.is_empty() {
                call
            } else if post.is_empty() {
                format!("{{ {}{} }}", pre, call)
            } else {
                let r = self.fresh();
                format!("{{ {}let {} = {}; {}{} }}", pre, r, call, post, r)
            };
            return Ok(Val { code, rp: rp_of(&ret_ty), ty: ret_ty, refc: None });
        }
        // Through the dispatcher: the callee is interpreted.
        let a = self.fresh();
        let mut pre = format!("let mut {} = it.take_frame(); ", a);
        for arg in args {
            let code = self.expr_as(arg, Rp::V)?;
            pre.push_str(&format!("{}.push({}); ", a, code));
        }
        if wbs.is_empty() {
            return Ok(Val::v(format!("{{ {}n::call_dyn(it, {}, {}, {})? }}", pre, fid, a, s), ret_ty));
        }
        let (r, fr) = (self.fresh(), self.fresh());
        let mut post = String::new();
        for (pi, place) in wbs {
            let (take, put_a, put_b) = self.take_put(place, &mut pre)?;
            pre.push_str(&format!("{}[{}] = {}; ", a, pi, take));
            post.push_str(&format!("{}std::mem::take(&mut {}[{}]){}", put_a, fr, pi, put_b));
        }
        Ok(Val::v(format!("{{ {}let ({}, mut {}) = it.call({}, {}, &[], {})?; {}it.give_frame({}); {} }}", pre, r, fr, fid, a, s, post, fr, r), ret_ty))
    }

    /// A call through an interface. Which function runs depends on the receiver's class, so the
    /// callee is looked up when the call happens (`Interp::method_target`, the very function the
    /// interpreter uses) and then called through the dispatcher, like any dynamic call.
    fn call_method(&mut self, iid: u32, mi: u32, args: &[CExpr], wbs: &[(u32, Place)], span: Span) -> G<Val> {
        let prog = self.g.prog;
        let ret_ty = match prog.meta.ifaces.get(iid as usize).and_then(|i| i.methods.get(mi as usize)) {
            Some(m) => prog.fns[m.func as usize].ret.clone(),
            None => return Err("a call to an unknown interface method".to_string()),
        };
        let s = sp(span);
        let (a, f) = (self.fresh(), self.fresh());
        let mut pre = format!("let mut {} = it.take_frame(); ", a);
        for arg in args {
            let code = self.expr_as(arg, Rp::V)?;
            pre.push_str(&format!("{}.push({}); ", a, code));
        }
        let mut post = String::new();
        let fr = self.fresh();
        for (pi, place) in wbs {
            let (take, put_a, put_b) = self.take_put(place, &mut pre)?;
            pre.push_str(&format!("{}[{}] = {}; ", a, pi, take));
            post.push_str(&format!("{}std::mem::take(&mut {}[{}]){}", put_a, fr, pi, put_b));
        }
        let target = format!("let {} = it.method_target({}, {}, &{}[0], {})?; ", f, iid, mi, a, s);
        if wbs.is_empty() {
            return Ok(Val::v(format!("{{ {}{}n::call_dyn(it, {}, {}, {})? }}", pre, target, f, a, s), ret_ty));
        }
        let r = self.fresh();
        Ok(Val::v(format!("{{ {}{}let ({}, mut {}) = it.call({}, {}, &[], {})?; {}it.give_frame({}); {} }}", pre, target, r, fr, f, a, s, post, fr, r), ret_ty))
    }

    /// The steps and evaluated keys of a place, as Rust expressions.
    fn place_parts(&mut self, place: &Place) -> G<(String, String, usize)> {
        let mut steps = Vec::new();
        let mut keys = Vec::new();
        for step in &place.path {
            match step {
                Step::Field(i) => {
                    steps.push(format!("PStep::Field({})", i));
                    keys.push("Value::None".to_string());
                }
                Step::Index(e, span) => {
                    steps.push(format!("PStep::Index({})", sp(*span)));
                    keys.push(self.expr_as(e, Rp::V)?);
                }
            }
        }
        Ok((format!("[{}]", steps.join(", ")), format!("[{}]", keys.join(", ")), place.path.len()))
    }

    /// Code that moves the value out of a place (a `Value` expression) and
    /// code that moves one back in (`<prefix> value <suffix>`). Keys are
    /// evaluated once, into `pre`.
    fn take_put(&mut self, place: &Place, pre: &mut String) -> G<(String, String, String)> {
        let n = place.path.len();
        match place.root {
            Root::Local(sl) => {
                let slot = self.slot(sl);
                let rp = self.slots[sl as usize];
                if n == 0 {
                    return Ok(if rp == Rp::V {
                        (format!("std::mem::take(&mut {})", slot), format!("{} = ", slot), "; ".to_string())
                    } else {
                        let read = conv(Val { code: slot.clone(), rp, ty: Type::Unknown, refc: None }, Rp::V);
                        let write = conv(Val::v("__v".to_string(), Type::Unknown), rp);
                        (read, format!("{} = {{ let __v = ", slot), format!("; {} }}; ", write))
                    });
                }
                if rp != Rp::V {
                    return Err("a path into a scalar variable".to_string());
                }
                let (steps, keys, _) = self.place_parts(place)?;
                let k = self.fresh();
                pre.push_str(&format!("let {}: [Value; {}] = {}; ", k, n, keys));
                Ok((
                    format!("n::place_take(it, &mut {}, &{}, &{})?", slot, steps, k),
                    format!("n::place_put(it, &mut {}, &{}, &{}, ", slot, steps, k),
                    ")?; ".to_string(),
                ))
            }
            Root::Global(g) => {
                if n == 0 {
                    return Ok((format!("n::with_global(it, {}, |r| Ok(std::mem::take(r)))?", g), format!("it.set_global({}, ", g), "); ".to_string()));
                }
                let (steps, keys, _) = self.place_parts(place)?;
                let k = self.fresh();
                pre.push_str(&format!("let {}: [Value; {}] = {}; ", k, n, keys));
                Ok((
                    format!("n::with_global(it, {}, |r| n::place_take(it, r, &{}, &{}))?", g, steps, k),
                    format!("n::with_global(it, {}, |r| n::place_put(it, r, &{}, &{}, ", g, steps, k),
                    "))?; ".to_string(),
                ))
            }
        }
    }

    /// Static type of the value a place refers to, when it can be derived.
    fn place_ty(&self, place: &Place) -> Type {
        let mut ty = match place.root {
            Root::Local(s) => self.slot_ty[s as usize].clone(),
            Root::Global(g) => self.g.prog.global_types.get(g as usize).cloned().unwrap_or(Type::Unknown),
        };
        for step in &place.path {
            ty = match (step, &ty) {
                (Step::Field(i), Type::Class(cid, targs)) => self.g.prog.meta.classes.get(*cid as usize).and_then(|c| c.fields.get(*i as usize)).map(|f| f.ty.subst(targs)).unwrap_or(Type::Unknown),
                (Step::Index(..), Type::List(t)) => (**t).clone(),
                (Step::Index(..), Type::Dict(_, v)) => (**v).clone(),
                _ => Type::Unknown,
            };
        }
        ty
    }

    fn builtin(&mut self, b: B, args: &[CExpr], span: Span) -> G<Val> {
        let s = sp(span);
        let refs: Vec<&CExpr> = args.iter().collect();
        let mut vals = self.operands(&refs)?;
        let all_float = !vals.is_empty() && vals.iter().all(|v| v.ty == Type::Float);
        // Fast paths. Each mirrors the builtin exactly for the case it handles.
        if vals.len() == 1 {
            let ty = vals[0].ty.clone();
            match (b, &ty) {
                (B::Len, _) => return Ok(Val::typed(format!("n::len({})", rf(vals.pop().unwrap())), Rp::I)),
                (B::Truth, _) => {
                    let v = vals.pop().unwrap();
                    let code = match v.rp {
                        Rp::B => v.code,
                        Rp::I => format!("(({}) != 0)", v.code),
                        Rp::F => format!("(({}) != 0.0)", v.code),
                        Rp::V => format!("({}).truthy()", rf(v)),
                    };
                    return Ok(Val::typed(code, Rp::B));
                }
                (B::BoolToInt, Type::Bool) => return Ok(Val::typed(format!("(({}) as i64)", conv(vals.pop().unwrap(), Rp::B)), Rp::I)),
                (B::Abs, Type::Int) => return Ok(Val::typed(format!("n::iabs(it, {}, {})?", conv(vals.pop().unwrap(), Rp::I), s), Rp::I)),
                (B::Abs, Type::Float) | (B::MathFabs, Type::Float) => return Ok(Val::typed(format!("f64::abs({})", conv(vals.pop().unwrap(), Rp::F)), Rp::F)),
                (B::MathSqrt, Type::Float) => return Ok(Val::typed(format!("n::sqrt(it, {}, {})?", conv(vals.pop().unwrap(), Rp::F), s), Rp::F)),
                (B::MathSin | B::MathCos | B::MathTan | B::MathAsin | B::MathAcos | B::MathAtan | B::MathExp | B::MathRadians | B::MathDegrees, Type::Float) => {
                    let f = match b {
                        B::MathSin => "sin",
                        B::MathCos => "cos",
                        B::MathTan => "tan",
                        B::MathAsin => "asin",
                        B::MathAcos => "acos",
                        B::MathAtan => "atan",
                        B::MathExp => "exp",
                        B::MathRadians => "to_radians",
                        _ => "to_degrees",
                    };
                    return Ok(Val::typed(format!("f64::{}({})", f, conv(vals.pop().unwrap(), Rp::F)), Rp::F));
                }
                _ => {}
            }
        }
        if vals.len() == 2 && all_float {
            let f = match b {
                B::MathAtan2 => Some("atan2"),
                B::MathPow => Some("powf"),
                B::MathHypot => Some("hypot"),
                _ => None,
            };
            if let Some(f) = f {
                let y = conv(vals.pop().unwrap(), Rp::F);
                let x = conv(vals.pop().unwrap(), Rp::F);
                return Ok(Val::typed(format!("f64::{}({}, {})", f, x, y), Rp::F));
            }
        }
        let first_ty = vals.first().map(|v| v.ty.clone()).unwrap_or(Type::Unknown);
        let ty = match (b, &first_ty) {
            (B::Abs, Type::Int | Type::Float) => first_ty.clone(),
            (B::MinOf | B::MaxOf, Type::List(t)) => (**t).clone(),
            (B::Sorted | B::Reversed | B::ListCopy, Type::List(_)) => first_ty.clone(),
            _ => self.g.builtin_ret.get(&b).cloned().unwrap_or(Type::Unknown),
        };
        let argv: Vec<String> = vals.into_iter().map(|v| conv(v, Rp::V)).collect();
        Ok(Val::v(format!("n::b(it, B::{:?}, [{}], {})?", b, argv.join(", "), s), ty))
    }

    fn builtin_mut(&mut self, b: B, place: &Place, args: &[CExpr], span: Span) -> G<Val> {
        let s = sp(span);
        let target_ty = self.place_ty(place);
        let ty = match (b, &target_ty) {
            (B::ListPop, Type::List(t)) => (**t).clone(),
            _ => self.g.builtin_ret.get(&b).cloned().unwrap_or(Type::Unknown),
        };
        let n = place.path.len();
        if let Root::Local(sl) = place.root {
            if n > 0 && self.slots[sl as usize] != Rp::V {
                return Err("a path into a scalar variable".to_string());
            }
            if n == 0 && self.slots[sl as usize] != Rp::V {
                return Err("a mutating method on a scalar variable".to_string());
            }
        }
        // Arguments first, then the keys of the place (as the interpreter does).
        if b == B::ListAppend && n == 0 && args.len() == 1 {
            if let Root::Local(sl) = place.root {
                let x = self.expr_as(&args[0], Rp::V)?;
                let t = self.fresh();
                return Ok(Val::v(format!("{{ let {t} = {x}; n::list_append(it, &mut {slot}, {t}, {s})?; Value::None }}", t = t, x = x, slot = self.slot(sl), s = s), Type::NoneT));
            }
        }
        let argv = self.args_v(args)?;
        let (steps, keys, _) = self.place_parts(place)?;
        let (a, k) = (self.fresh(), self.fresh());
        let head = format!("let {a} = vec![{argv}]; let {k}: [Value; {n}] = {keys}; ", a = a, argv = argv, k = k, n = n, keys = keys);
        let code = match place.root {
            Root::Local(sl) => format!("{{ {head}it.call_builtin_mut(B::{b:?}, n::nav(it, &mut {slot}, &{steps}, &{k})?, {a}, {s})? }}", head = head, b = b, slot = self.slot(sl), steps = steps, k = k, a = a, s = s),
            Root::Global(g) => format!("{{ {head}n::with_global(it, {g}, |r| it.call_builtin_mut(B::{b:?}, n::nav(it, r, &{steps}, &{k})?, {a}, {s}))? }}", head = head, g = g, b = b, steps = steps, k = k, a = a, s = s),
        };
        Ok(Val::v(code, ty))
    }

    fn comprehension(&mut self, c: &Comp) -> G<Val> {
        let acc = self.fresh();
        let mut s = String::from("{ ");
        match c.kind {
            CompKind::List => s.push_str(&format!("let mut {}: Vec<Value> = Vec::new(); ", acc)),
            _ => s.push_str(&format!("let mut {} = n::Dict::new(); ", acc)),
        }
        self.comp_clause(c, 0, &acc, &mut s)?;
        s.push_str(&match c.kind {
            CompKind::List => format!("Value::list({}) }}", acc),
            CompKind::Set => format!("Value::set({}) }}", acc),
            CompKind::Dict => format!("Value::dict({}) }}", acc),
        });
        Ok(Val::v(s, Type::Unknown))
    }

    fn comp_clause(&mut self, c: &Comp, ci: usize, acc: &str, s: &mut String) -> G<()> {
        if ci == c.clauses.len() {
            let elt = self.expr_as(&c.elt, Rp::V)?;
            match c.kind {
                CompKind::List => s.push_str(&format!("{}.push({}); ", acc, elt)),
                CompKind::Set => s.push_str(&format!("{{ let k = {}; {}.insert(k, Value::None); }} ", elt, acc)),
                CompKind::Dict => {
                    let val = match &c.val {
                        Some(e) => self.expr_as(e, Rp::V)?,
                        None => "Value::None".to_string(),
                    };
                    s.push_str(&format!("{{ let k = {}; let v = {}; {}.insert(k, v); }} ", elt, val, acc));
                }
            }
            return Ok(());
        }
        let clause = &c.clauses[ci];
        let (items, item, label) = (self.fresh(), self.fresh(), self.label());
        let iter = self.expr_ref(&clause.iter)?;
        s.push_str(&format!("let {items} = it.iter_items({iter}); '{label}: for {item} in {items}.iter() {{ it.tick(n::NOSPAN)?; ", items = items, iter = iter, label = label, item = item));
        let test = self.pat(&clause.pat, &item)?;
        s.push_str(&format!("if !({}) {{ continue; }} ", test));
        for cond in &clause.conds {
            let cc = self.expr_as(cond, Rp::B)?;
            s.push_str(&format!("if !({}) {{ continue '{}; }} ", cc, label));
        }
        self.comp_clause(c, ci + 1, acc, s)?;
        s.push_str("} ");
        Ok(())
    }

    // ---------------------------------------------------------- patterns

    /// Statement that stores the value behind `v` (an expression of type `&Value`) into a variable.
    fn store_from_ref(&self, root: Root, v: &str) -> String {
        match root {
            Root::Local(s) => {
                let rp = self.slots[s as usize];
                let code = match rp {
                    Rp::V => format!("{}.clone()", v),
                    _ => conv(Val::v(v.to_string(), Type::Unknown), rp),
                };
                format!("{} = {};", self.slot(s), code)
            }
            Root::Global(g) => format!("it.set_global({}, {}.clone());", g, v),
        }
    }

    /// A boolean Rust expression that tests `v` (of type `&Value`) against a
    /// pattern, binding variables on the way (as the interpreter does).
    fn pat(&mut self, p: &CPat, v: &str) -> G<String> {
        Ok(match p {
            CPat::Wild => "true".to_string(),
            CPat::Bind(root) => format!("({{ {} true }})", self.store_from_ref(*root, v)),
            CPat::BindSome(root) => format!("(!{}.is_none() && {{ {} true }})", v, self.store_from_ref(*root, v)),
            CPat::Lit(l) => {
                let k = self.constant(l)?;
                format!("n::eq({}, {})", v, rf(k))
            }
            CPat::IsNone => format!("{}.is_none()", v),
            CPat::Variant(vi, subs) => {
                let e = self.fresh();
                let mut parts = Vec::new();
                for (i, sub) in subs.iter().enumerate() {
                    parts.push(self.pat(sub, &format!("n::at(&{}.fields, {})", e, i))?);
                }
                let body = if parts.is_empty() { "true".to_string() } else { parts.join(" && ") };
                format!("(match {} {{ Value::Enum({e}) if {e}.variant == {vi} => {{ {body} }} _ => false }})", v, e = e, vi = vi, body = body)
            }
            CPat::Ok(sub) | CPat::Err(sub) => {
                let x = self.fresh();
                let inner = self.pat(sub, &format!("(&**{})", x))?;
                let ctor = if matches!(p, CPat::Ok(_)) { "Ok" } else { "Err" };
                format!("(match {} {{ Value::{}({}) => {{ {} }} _ => false }})", v, ctor, x, inner)
            }
            CPat::Tuple(subs) => {
                let x = self.fresh();
                let mut parts = Vec::new();
                for (i, sub) in subs.iter().enumerate() {
                    parts.push(self.pat(sub, &format!("(&{}[{}])", x, i))?);
                }
                let body = if parts.is_empty() { "true".to_string() } else { parts.join(" && ") };
                format!("(match {} {{ Value::Tuple({x}) | Value::List({x}) if {x}.len() == {n} => {{ {body} }} _ => false }})", v, x = x, n = subs.len(), body = body)
            }
            CPat::Or(alts) => {
                let mut parts = Vec::new();
                for a in alts {
                    parts.push(self.pat(a, v)?);
                }
                if parts.is_empty() { "false".to_string() } else { format!("({})", parts.join(" || ")) }
            }
        })
    }

    // -------------------------------------------------------- statements

    fn block(&mut self, stmts: &[CStmt], out: &mut String, ind: usize) -> G<()> {
        for s in stmts {
            self.stmt(s, out, ind)?;
        }
        Ok(())
    }

    fn store(&mut self, root: Root, e: &CExpr) -> G<String> {
        Ok(match root {
            Root::Local(s) => {
                let code = self.expr_as(e, self.slots[s as usize])?;
                format!("{} = {};", self.slot(s), code)
            }
            Root::Global(g) => format!("it.set_global({}, {});", g, self.expr_as(e, Rp::V)?),
        })
    }

    fn stmt(&mut self, s: &CStmt, out: &mut String, ind: usize) -> G<()> {
        match s {
            CStmt::Expr(e) => {
                if !matches!(e, CExpr::Const(_)) {
                    let v = self.expr(e)?;
                    line(out, ind, &format!("let _ = {};", v.code));
                }
            }
            CStmt::Store(root, e) => {
                let st = self.store(*root, e)?;
                line(out, ind, &st);
            }
            CStmt::StorePlace(place, value, span) => {
                let n = place.path.len();
                if n == 0 {
                    let st = self.store(place.root, value)?;
                    line(out, ind, &st);
                    return Ok(());
                }
                let sx = sp(*span);
                let v = self.expr_as(value, Rp::V)?;
                let tv = self.fresh();
                if let Root::Local(sl) = place.root {
                    if self.slots[sl as usize] != Rp::V {
                        return Err("a path into a scalar variable".to_string());
                    }
                    let slot = self.slot(sl);
                    if n == 1 {
                        match &place.path[0] {
                            Step::Field(i) => line(out, ind, &format!("{{ let {tv} = {v}; it.store_field(&mut {slot}, {i}, {tv}, {sx})?; }}", tv = tv, v = v, slot = slot, i = i, sx = sx)),
                            Step::Index(k, _) => {
                                let kv = self.expr(k)?;
                                let tk = self.fresh();
                                if kv.ty == Type::Int {
                                    line(out, ind, &format!("{{ let {tv} = {v}; let {tk} = {k}; n::list_set(it, &mut {slot}, {tk}, {tv}, {sx})?; }}", tv = tv, v = v, tk = tk, k = conv(kv, Rp::I), slot = slot, sx = sx));
                                } else {
                                    line(out, ind, &format!("{{ let {tv} = {v}; let {tk} = {k}; it.store_index(&mut {slot}, {tk}, {tv}, {sx})?; }}", tv = tv, v = v, tk = tk, k = conv(kv, Rp::V), slot = slot, sx = sx));
                                }
                            }
                        }
                        return Ok(());
                    }
                }
                let (steps, keys, _) = self.place_parts(place)?;
                let tk = self.fresh();
                let head = format!("let {tv} = {v}; let {tk}: [Value; {n}] = {keys}; ", tv = tv, v = v, tk = tk, n = n, keys = keys);
                match place.root {
                    Root::Local(sl) => line(out, ind, &format!("{{ {head}n::place_store(it, &mut {slot}, &{steps}, {tk}, {tv}, {sx})?; }}", head = head, slot = self.slot(sl), steps = steps, tk = tk, tv = tv, sx = sx)),
                    Root::Global(g) => line(out, ind, &format!("{{ {head}n::with_global(it, {g}, |r| n::place_store(it, r, &{steps}, {tk}, {tv}, {sx}))?; }}", head = head, g = g, steps = steps, tk = tk, tv = tv, sx = sx)),
                }
            }
            CStmt::Unpack(pat, e, span) => {
                let v = self.expr_as(e, Rp::V)?;
                let t = self.fresh();
                let test = self.pat(pat, &format!("(&{})", t))?;
                line(out, ind, &format!("{{ let {t} = {v}; if !({test}) {{ return Err(it.unpack_fail(&{t}, {sx})); }} }}", t = t, v = v, test = test, sx = sp(*span)));
            }
            CStmt::If(c, a, b) => {
                let cc = self.expr_as(c, Rp::B)?;
                line(out, ind, &format!("if {} {{", cc));
                self.block(a, out, ind + 1)?;
                if !b.is_empty() {
                    line(out, ind, "} else {");
                    self.block(b, out, ind + 1)?;
                }
                line(out, ind, "}");
            }
            CStmt::While(c, body) => {
                let l = self.label();
                line(out, ind, &format!("'{}: loop {{", l));
                line(out, ind + 1, "it.tick(n::NOSPAN)?;");
                let cc = self.expr_as(c, Rp::B)?;
                line(out, ind + 1, &format!("if !({}) {{ break; }}", cc));
                self.loops.push(LoopCtx::Plain(l));
                let r = self.block(body, out, ind + 1);
                self.loops.pop();
                r?;
                line(out, ind, "}");
            }
            CStmt::ForRange { var, start, stop, step, body, span } => {
                let a = self.expr_as(start, Rp::I)?;
                let b = self.expr_as(stop, Rp::I)?;
                let unit = matches!(step, CExpr::Const(Value::Int(1)));
                let c = if unit { String::new() } else { self.expr_as(step, Rp::I)? };
                let (l, next, end, st, cur) = (self.label(), self.fresh(), self.fresh(), self.fresh(), self.fresh());
                let sx = sp(*span);
                line(out, ind, "{");
                line(out, ind + 1, &format!("let mut {}: i64 = {};", next, a));
                line(out, ind + 1, &format!("let {}: i64 = {};", end, b));
                if unit {
                    line(out, ind + 1, &format!("'{}: while {} < {} {{", l, next, end));
                    line(out, ind + 2, &format!("let {} = {}; {} += 1;", cur, next, next));
                } else {
                    line(out, ind + 1, &format!("let {}: i64 = {};", st, c));
                    line(out, ind + 1, &format!("if {} == 0 {{ return Err(it.mk_trap({}, \"range() step must not be zero\")); }}", st, sx));
                    line(out, ind + 1, &format!("'{l}: while ({st} > 0 && {next} < {end}) || ({st} < 0 && {next} > {end}) {{", l = l, st = st, next = next, end = end));
                    line(out, ind + 2, &format!("let {cur} = {next}; {next} = match {cur}.checked_add({st}) {{ Some(x) => x, None => {end} }};", cur = cur, next = next, st = st, end = end));
                }
                line(out, ind + 2, &format!("it.tick({})?;", sx));
                let bind = match var {
                    Root::Local(sl) => format!("{} = {};", self.slot(*sl), conv(Val::typed(cur.clone(), Rp::I), self.slots[*sl as usize])),
                    Root::Global(g) => format!("it.set_global({}, Value::Int({}));", g, cur),
                };
                line(out, ind + 2, &bind);
                self.loops.push(LoopCtx::Plain(l));
                let r = self.block(body, out, ind + 2);
                self.loops.pop();
                r?;
                line(out, ind + 1, "}");
                line(out, ind, "}");
            }
            CStmt::ForEach { pat, iter, body, span } => {
                let it_ref = self.expr_ref(iter)?;
                let (l, items, item) = (self.label(), self.fresh(), self.fresh());
                let sx = sp(*span);
                line(out, ind, "{");
                line(out, ind + 1, &format!("let {} = it.iter_items({});", items, it_ref));
                line(out, ind + 1, &format!("'{}: for {} in {}.iter() {{", l, item, items));
                line(out, ind + 2, &format!("it.tick({})?;", sx));
                match pat {
                    CPat::Bind(root) => {
                        let st = self.store_from_ref(*root, &item);
                        line(out, ind + 2, &st);
                    }
                    other => {
                        let test = self.pat(other, &item)?;
                        line(out, ind + 2, &format!("if !({}) {{ return Err(it.unpack_fail({}, {})); }}", test, item, sx));
                    }
                }
                self.loops.push(LoopCtx::Plain(l));
                let r = self.block(body, out, ind + 2);
                self.loops.pop();
                r?;
                line(out, ind + 1, "}");
                line(out, ind, "}");
            }
            CStmt::ForEachMut { var, place, body, span } => {
                let n = place.path.len();
                if let Root::Local(sl) = place.root {
                    if self.slots[sl as usize] != Rp::V {
                        return Err("`for x in mut` over a scalar variable".to_string());
                    }
                }
                let (steps, keys, _) = self.place_parts(place)?;
                let (l, bl, k, i, elem, fl) = (self.label(), self.label(), self.fresh(), self.fresh(), self.fresh(), self.fresh());
                let sx = sp(*span);
                let (take, put_a, put_b) = match place.root {
                    Root::Local(sl) => {
                        let slot = self.slot(sl);
                        (
                            format!("n::elem_take(n::nav(it, &mut {}, &{}, &{})?, {})", slot, steps, k, i),
                            format!("n::elem_put(n::nav(it, &mut {}, &{}, &{})?, {}, ", slot, steps, k, i),
                            ");".to_string(),
                        )
                    }
                    Root::Global(g) => (
                        format!("n::with_global(it, {}, |r| Ok(n::elem_take(n::nav(it, r, &{}, &{})?, {})))?", g, steps, k, i),
                        format!("n::with_global(it, {}, |r| {{ n::elem_put(n::nav(it, r, &{}, &{})?, {}, ", g, steps, k, i),
                        "); Ok(()) })?;".to_string(),
                    ),
                };
                let (bind, load) = match var {
                    Root::Local(sl) => {
                        let rp = self.slots[*sl as usize];
                        let slot = self.slot(*sl);
                        (
                            format!("{} = {};", slot, conv(Val::v(elem.clone(), Type::Unknown), rp)),
                            if rp == Rp::V { format!("std::mem::take(&mut {})", slot) } else { conv(Val { code: slot, rp, ty: Type::Unknown, refc: None }, Rp::V) },
                        )
                    }
                    Root::Global(g) => (format!("it.set_global({}, {});", g, elem), format!("it.global({})", g)),
                };
                line(out, ind, "{");
                line(out, ind + 1, &format!("let {}: [Value; {}] = {};", k, n, keys));
                line(out, ind + 1, &format!("let mut {}: usize = 0;", i));
                line(out, ind + 1, &format!("'{}: loop {{", l));
                line(out, ind + 2, &format!("it.tick({})?;", sx));
                line(out, ind + 2, &format!("let {} = match {} {{ Some(x) => x, None => break }};", elem, take));
                line(out, ind + 2, &bind);
                line(out, ind + 2, &format!("let {}: n::Flow<{}> = '{}: {{", fl, rust_ty(self.ret), bl));
                self.loops.push(LoopCtx::MutBody(bl.clone()));
                self.rets.push(bl);
                let r = self.block(body, out, ind + 3);
                self.rets.pop();
                self.loops.pop();
                r?;
                line(out, ind + 3, "n::Flow::Next");
                line(out, ind + 2, "};");
                line(out, ind + 2, &format!("{}{}{}", put_a, load, put_b));
                let ret = self.ret_expr("x");
                line(out, ind + 2, &format!("match {} {{ n::Flow::Next => {{}} n::Flow::Break => break, n::Flow::Return(x) => {{ {}; }} }}", fl, ret));
                line(out, ind + 2, &format!("{} += 1;", i));
                line(out, ind + 1, "}");
                line(out, ind, "}");
            }
            CStmt::Return(e) => {
                let code = match e {
                    Some(e) => self.expr_as(e, self.ret)?,
                    None => default_of(self.ret).to_string(),
                };
                let st = self.ret_expr(&code);
                line(out, ind, &format!("{};", st));
            }
            CStmt::Break => match self.loops.last() {
                Some(LoopCtx::Plain(l)) => line(out, ind, &format!("break '{};", l)),
                Some(LoopCtx::MutBody(b)) => line(out, ind, &format!("break '{} n::Flow::Break;", b)),
                None => return Err("`break` outside a loop".to_string()),
            },
            CStmt::Continue => match self.loops.last() {
                Some(LoopCtx::Plain(l)) => line(out, ind, &format!("continue '{};", l)),
                Some(LoopCtx::MutBody(b)) => line(out, ind, &format!("break '{} n::Flow::Next;", b)),
                None => return Err("`continue` outside a loop".to_string()),
            },
            CStmt::Assert(c, msg, span, src) => {
                let cc = self.expr_as(c, Rp::B)?;
                let m = match msg {
                    Some(m) => format!("Some({})", self.expr_as(m, Rp::V)?),
                    None => "None".to_string(),
                };
                line(out, ind, &format!("if !({}) {{ return Err(it.assert_fail({}, {}, {:?})); }}", cc, m, sp(*span), src));
            }
            CStmt::Match(subject, arms, span) => {
                let v = self.expr_as(subject, Rp::V)?;
                let (l, subj) = (self.label(), self.fresh());
                line(out, ind, &format!("'{}: {{", l));
                line(out, ind + 1, &format!("let {} = {};", subj, v));
                for arm in arms {
                    let mut test = self.pat(&arm.pat, &format!("(&{})", subj))?;
                    if let Some(g) = &arm.guard {
                        test = format!("{} && {}", test, self.expr_as(g, Rp::B)?);
                    }
                    line(out, ind + 1, &format!("if {} {{", test));
                    self.block(&arm.body, out, ind + 2)?;
                    line(out, ind + 2, &format!("break '{};", l));
                    line(out, ind + 1, "}");
                }
                line(out, ind + 1, &format!("return Err(it.no_case(&{}, {}));", subj, sp(*span)));
                line(out, ind, "}");
            }
            CStmt::Del(place, key, span) => {
                let n = place.path.len();
                let kc = self.expr_as(key, Rp::V)?;
                let (steps, keys, _) = self.place_parts(place)?;
                let (dk, k) = (self.fresh(), self.fresh());
                let sx = sp(*span);
                let head = format!("let {dk} = {kc}; let {k}: [Value; {n}] = {keys}; ", dk = dk, kc = kc, k = k, n = n, keys = keys);
                match place.root {
                    Root::Local(sl) => {
                        if self.slots[sl as usize] != Rp::V {
                            return Err("`del` on a scalar variable".to_string());
                        }
                        line(out, ind, &format!("{{ {head}it.del_from(n::nav(it, &mut {slot}, &{steps}, &{k})?, &{dk}, {sx})?; }}", head = head, slot = self.slot(sl), steps = steps, k = k, dk = dk, sx = sx));
                    }
                    Root::Global(g) => line(out, ind, &format!("{{ {head}n::with_global(it, {g}, |r| it.del_from(n::nav(it, r, &{steps}, &{k})?, &{dk}, {sx}))?; }}", head = head, g = g, steps = steps, k = k, dk = dk, sx = sx)),
                }
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------- building

/// The runtime's own source, embedded so that `iris build --aot` needs
/// nothing but this executable and a Rust compiler. (Keep in step with
/// `lib.rs`; a unit test checks it.)
pub const RUNTIME_SOURCES: &[(&str, &str)] = &[
    ("lib.rs", include_str!("lib.rs")),
    ("agent.rs", include_str!("agent.rs")),
    ("aot.rs", include_str!("aot.rs")),
    ("app.rs", include_str!("app.rs")),
    ("ast.rs", include_str!("ast.rs")),
    ("browser.rs", include_str!("browser.rs")),
    ("builtins.rs", include_str!("builtins.rs")),
    ("cdp.rs", include_str!("cdp.rs")),
    ("check.rs", include_str!("check.rs")),
    ("check_expr.rs", include_str!("check_expr.rs")),
    ("clock.rs", include_str!("clock.rs")),
    ("convert.rs", include_str!("convert.rs")),
    ("diag.rs", include_str!("diag.rs")),
    ("driver.rs", include_str!("driver.rs")),
    ("explain.rs", include_str!("explain.rs")),
    ("fmt.rs", include_str!("fmt.rs")),
    ("goal.rs", include_str!("goal.rs")),
    ("interp.rs", include_str!("interp.rs")),
    ("ir.rs", include_str!("ir.rs")),
    ("json.rs", include_str!("json.rs")),
    ("lexer.rs", include_str!("lexer.rs")),
    ("llm.rs", include_str!("llm.rs")),
    ("mcp.rs", include_str!("mcp.rs")),
    ("native.rs", include_str!("native.rs")),
    ("net.rs", include_str!("net.rs")),
    ("parser.rs", include_str!("parser.rs")),
    ("rtext.rs", include_str!("rtext.rs")),
    ("types.rs", include_str!("types.rs")),
    ("value.rs", include_str!("value.rs")),
    ("wasm_backend.rs", include_str!("wasm_backend.rs")),
    ("web.rs", include_str!("web.rs")),
    ("prelude.iris", include_str!("prelude.iris")),
    ("primer.md", include_str!("primer.md")),
];

fn rustc() -> String {
    std::env::var("IRIS_RUSTC").unwrap_or_else(|_| "rustc".to_string())
}

fn extra_flags() -> Vec<String> {
    std::env::var("IRIS_RUSTFLAGS").map(|s| s.split_whitespace().map(|x| x.to_string()).collect()).unwrap_or_default()
}

/// `rustc -vV`, or an explanation of what is missing.
pub fn rustc_version() -> Result<String, String> {
    let out = std::process::Command::new(rustc()).arg("-vV").output().map_err(|e| {
        format!(
            "cannot run `rustc` ({}).\n  `--aot` uses the Rust compiler as its code generator (as Nim uses a C compiler).\n  Install it from https://rustup.rs, or build without `--aot` (that needs no toolchain).",
            e
        )
    })?;
    if !out.status.success() {
        return Err(format!("`rustc -vV` failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn cache_root() -> std::path::PathBuf {
    use std::path::PathBuf;
    if let Ok(d) = std::env::var("IRIS_CACHE") {
        return PathBuf::from(d);
    }
    if cfg!(windows) {
        if let Ok(d) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(d).join("iris").join("cache");
        }
    }
    if let Ok(d) = std::env::var("XDG_CACHE_HOME") {
        return PathBuf::from(d).join("iris");
    }
    if let Ok(d) = std::env::var("HOME") {
        return PathBuf::from(d).join(".cache").join("iris");
    }
    std::env::temp_dir().join("iris-cache")
}

fn fnv(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for p in parts {
        for b in p.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Identity of this `iris` executable: a rebuilt toolchain must not reuse programs that an
/// older one compiled.
fn toolchain_id() -> u64 {
    let meta = std::env::current_exe().ok().and_then(|p| std::fs::metadata(p).ok());
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified = meta.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    fnv(&[env!("CARGO_PKG_VERSION"), &len.to_string(), &modified.to_string()])
}

/// Where the compiled build of a program run with `iris run` is kept (see `driver::cmd_run`).
pub fn run_cache_dir(fingerprint: u64) -> std::path::PathBuf {
    cache_root().join("run").join(format!("{:016x}-{:016x}", fingerprint, toolchain_id()))
}

pub fn run_cache_exe() -> &'static str {
    if cfg!(windows) {
        "program.exe"
    } else {
        "program"
    }
}

/// Keep the run cache bounded: the builds that were made longest ago go first.
pub fn prune_run_cache(keep: usize) {
    let Ok(rd) = std::fs::read_dir(cache_root().join("run")) else { return };
    let mut dirs: Vec<(std::time::SystemTime, std::path::PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path()))
        .collect();
    dirs.sort();
    let extra = dirs.len().saturating_sub(keep);
    for (_, dir) in dirs.into_iter().take(extra) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn tail(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// The runtime compiled as a Rust library for `target` (the host when `None`).
/// Built once per Rust version and cached; `IRIS_RT_RLIB` overrides it.
pub fn ensure_runtime(target: Option<&str>) -> Result<std::path::PathBuf, String> {
    if let Ok(p) = std::env::var("IRIS_RT_RLIB") {
        return Ok(std::path::PathBuf::from(p));
    }
    let version = rustc_version()?;
    let flags = extra_flags().join(" ");
    let mut parts: Vec<&str> = vec![&version, target.unwrap_or(""), &flags, env!("CARGO_PKG_VERSION")];
    for (name, text) in RUNTIME_SOURCES {
        parts.push(name);
        parts.push(text);
    }
    let key = fnv(&parts);
    let root = cache_root();
    let dir = root.join(format!("rt-{:016x}", key));
    let rlib = dir.join("libiris_rt.rlib");
    if rlib.exists() {
        return Ok(rlib);
    }
    eprintln!("[iris] compiling the runtime for ahead-of-time builds (once per Rust version; about a minute)...");
    let tmp = root.join(format!("rt-{:016x}.tmp{}", key, std::process::id()));
    let src = tmp.join("src");
    std::fs::create_dir_all(&src).map_err(|e| format!("cannot create {}: {}", src.display(), e))?;
    for (name, text) in RUNTIME_SOURCES {
        std::fs::write(src.join(name), text).map_err(|e| format!("cannot write {}: {}", name, e))?;
    }
    let mut cmd = std::process::Command::new(rustc());
    cmd.args(["--crate-name", "iris_rt", "--crate-type", "rlib", "--edition", "2021", "-C", "opt-level=3", "-C", "debuginfo=0", "--cap-lints", "allow"]);
    if let Some(t) = target {
        cmd.args(["--target", t]);
    }
    cmd.args(extra_flags());
    cmd.arg("-o").arg(tmp.join("libiris_rt.rlib")).arg(src.join("lib.rs"));
    cmd.env("CARGO_PKG_VERSION", env!("CARGO_PKG_VERSION"));
    let out = cmd.output().map_err(|e| format!("cannot run `rustc`: {}", e))?;
    if !out.status.success() {
        let _ = std::fs::remove_dir_all(&tmp);
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        if let Some(t) = target {
            if err.contains("can't find crate for `std`") || err.contains("may not be installed") {
                return Err(format!("the Rust standard library for `{}` is not installed.\n  Add it with:  rustup target add {}", t, t));
            }
        }
        return Err(format!("the runtime did not compile:\n{}", tail(&err, 30)));
    }
    if std::fs::rename(&tmp, &dir).is_err() {
        // Another build finished first.
        let _ = std::fs::remove_dir_all(&tmp);
    }
    if rlib.exists() {
        Ok(rlib)
    } else {
        Err(format!("the compiled runtime is missing from {}", dir.display()))
    }
}

/// Extra linker settings for a cross-compiled target. Linux/musl executables
/// are fully static, and the Rust toolchain ships both the linker (`rust-lld`)
/// and the C runtime objects for them, so they can be linked from any host
/// without a C toolchain.
fn link_flags(target: Option<&str>) -> Vec<&'static str> {
    match target {
        Some(t) if t.contains("-linux-musl") && !cfg!(target_os = "linux") => vec!["-C", "linker=rust-lld", "-C", "linker-flavor=ld.lld", "-C", "link-self-contained=yes"],
        _ => Vec::new(),
    }
}

/// Compile generated source (already written to `main_rs`) into an executable.
pub fn compile_program(main_rs: &std::path::Path, output: &str, rlib: &std::path::Path, target: Option<&str>) -> Result<(), String> {
    let mut cmd = std::process::Command::new(rustc());
    cmd.args(["--crate-name", "iris_program", "--edition", "2021", "-C", "opt-level=3", "-C", "debuginfo=0", "-C", "strip=symbols", "--cap-lints", "allow"]);
    if let Some(t) = target {
        cmd.args(["--target", t]);
    }
    cmd.args(link_flags(target));
    // The Microsoft linker writes a .pdb next to the executable even for a stripped
    // build; a shipped program should be one file.
    let msvc = match target {
        Some(t) => t.contains("msvc"),
        None => cfg!(target_env = "msvc"),
    };
    if msvc {
        cmd.args(["-C", "link-arg=/DEBUG:NONE"]);
    }
    cmd.args(extra_flags());
    cmd.arg("--extern").arg(format!("iris_rt={}", rlib.display()));
    cmd.arg("-o").arg(output).arg(main_rs);
    let out = cmd.output().map_err(|e| format!("cannot run `rustc`: {}", e))?;
    if !out.status.success() {
        return Err(format!(
            "the generated code did not compile — this is a bug in Iris, not in your program.\n  Generated source: {}\n{}",
            main_rs.display(),
            tail(&String::from_utf8_lossy(&out.stderr), 40)
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Every module of the runtime must be embedded, or `--aot` builds a stale runtime.
    #[test]
    fn runtime_sources_are_complete() {
        let lib = include_str!("lib.rs");
        for l in lib.lines() {
            let l = l.trim();
            let Some(rest) = l.strip_prefix("pub mod ") else { continue };
            for name in rest.trim_end_matches(';').split(',') {
                let name = name.trim().trim_end_matches(';');
                if name.is_empty() {
                    continue;
                }
                let file = format!("{}.rs", name);
                assert!(super::RUNTIME_SOURCES.iter().any(|(n, _)| *n == file), "{} is missing from RUNTIME_SOURCES", file);
            }
        }
    }
}
