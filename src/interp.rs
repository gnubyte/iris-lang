//! Tree-walking interpreter over the Core IR.
//!
//! Tasks (`spawn`) run on real OS threads. That is safe without locks in user
//! code because values are immutable-or-uniquely-owned (copy-on-write): two
//! tasks can never observe each other's mutations.

use crate::ast::{BinOp, CmpOp};
use crate::convert::decode;
use crate::ir::*;
use crate::diag::Span;
use crate::fmt::format_value;
use crate::json::Json;
use crate::value::*;
use std::cell::Cell;
use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

pub struct Trap {
    pub msg: String,
    pub span: Span,
    pub stack: Vec<String>,
}

pub enum Unwind {
    Trap(Box<Trap>),
    /// Early return produced by `?`.
    Return(Value),
    Exit(i32),
}

pub type R<T> = Result<T, Unwind>;

pub enum Flow {
    Next,
    Break,
    Continue,
    Return(Value),
}

pub enum OutSink {
    Stdout,
    Buffer(String),
}

/// State shared by all tasks of one program run.
pub struct Runtime {
    pub globals: RwLock<Vec<Value>>,
    pub out: Mutex<OutSink>,
    pub args: Vec<String>,
    pub rng: Mutex<u64>,
    pub next_id: AtomicI64,
    pub cancel: AtomicBool,
    /// Wall-clock time at start, in seconds (the base for `time.monotonic()`).
    pub started: f64,
    pub ext: crate::rtext::Ext,
}

impl Runtime {
    pub fn new(nglobals: usize, args: Vec<String>, ext: crate::rtext::Ext) -> Runtime {
        let seed = match std::env::var("IRIS_SEED").ok().and_then(|s| s.parse::<u64>().ok()) {
            Some(s) => s,
            None => (crate::clock::unix_secs() * 1.0e6) as u64 ^ 0x9E3779B97F4A7C15,
        };
        Runtime {
            globals: RwLock::new(vec![Value::None; nglobals]),
            out: Mutex::new(OutSink::Stdout),
            args,
            rng: Mutex::new(seed | 1),
            next_id: AtomicI64::new(1),
            cancel: AtomicBool::new(false),
            started: crate::clock::unix_secs(),
            ext,
        }
    }

    pub fn fresh_id(&self) -> i64 {
        self.next_id.fetch_add(1, AtomicOrdering::SeqCst)
    }

    /// splitmix64
    pub fn next_u64(&self) -> u64 {
        let mut s = self.rng.lock().unwrap();
        *s = s.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = *s;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }

    pub fn write_out(&self, s: &str) {
        let mut out = self.out.lock().unwrap();
        match &mut *out {
            OutSink::Stdout => {
                use std::io::Write;
                let stdout = std::io::stdout();
                let mut lock = stdout.lock();
                let _ = lock.write_all(s.as_bytes());
                let _ = lock.flush();
            }
            OutSink::Buffer(b) => b.push_str(s),
        }
    }

    /// Redirect `print` into a buffer; returns the previous sink.
    pub fn capture(&self) -> OutSink {
        std::mem::replace(&mut *self.out.lock().unwrap(), OutSink::Buffer(String::new()))
    }

    /// Restore a previous sink and return what was captured.
    pub fn restore(&self, prev: OutSink) -> String {
        match std::mem::replace(&mut *self.out.lock().unwrap(), prev) {
            OutSink::Buffer(s) => s,
            OutSink::Stdout => String::new(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub const MAX_DEPTH: u32 = 3000;
/// The WebAssembly stack is small and fixed.
#[cfg(target_arch = "wasm32")]
pub const MAX_DEPTH: u32 = 400;
pub const MAIN_STACK: usize = 1024 * 1024 * 1024;
pub const TASK_STACK: usize = 256 * 1024 * 1024;

pub struct Interp {
    pub prog: Arc<Program>,
    pub rt: Arc<Runtime>,
    depth: Cell<u32>,
    ticks: Cell<u32>,
    pub deadline: Cell<Option<Instant>>,
    /// Recycled call frames / argument vectors, so calls do not hit the allocator.
    frames: std::cell::RefCell<Vec<Vec<Value>>>,
}

fn norm_index(i: i64, len: usize) -> Option<usize> {
    let n = len as i64;
    let j = if i < 0 { i + n } else { i };
    if j < 0 || j >= n {
        None
    } else {
        Some(j as usize)
    }
}

/// Python `slice.indices`.
fn slice_range(len: usize, start: Option<i64>, stop: Option<i64>, step: i64) -> Vec<usize> {
    let n = len as i64;
    let (lower, upper) = if step > 0 { (0, n) } else { (-1, n - 1) };
    let clamp = |v: Option<i64>, default: i64| -> i64 {
        match v {
            None => default,
            Some(s) if s < 0 => (s + n).max(lower),
            Some(s) => s.min(upper),
        }
    };
    let start = clamp(start, if step > 0 { lower } else { upper });
    let stop = clamp(stop, if step > 0 { upper } else { lower });
    let mut out = Vec::new();
    let mut i = start;
    while (step > 0 && i < stop) || (step < 0 && i > stop) {
        out.push(i as usize);
        i += step;
    }
    out
}

/// An integer that can be read without evaluating: a local slot or a literal.
#[inline(always)]
fn int_operand(e: &CExpr, fr: &[Value]) -> Option<i64> {
    match e {
        CExpr::Local(s) => match &fr[*s as usize] {
            Value::Int(i) => Some(*i),
            _ => None,
        },
        CExpr::Const(Value::Int(i)) => Some(*i),
        _ => None,
    }
}

#[inline]
pub fn floor_div(a: i64, b: i64) -> Option<i64> {
    let q = a.checked_div(b)?;
    if a % b != 0 && ((a < 0) != (b < 0)) {
        Some(q - 1)
    } else {
        Some(q)
    }
}

#[inline]
pub fn py_mod(a: i64, b: i64) -> Option<i64> {
    let r = a.checked_rem(b)?;
    if r != 0 && ((r < 0) != (b < 0)) {
        Some(r + b)
    } else {
        Some(r)
    }
}

impl Interp {
    pub fn new(prog: Arc<Program>, rt: Arc<Runtime>) -> Interp {
        Interp { prog, rt, depth: Cell::new(0), ticks: Cell::new(0), deadline: Cell::new(None), frames: std::cell::RefCell::new(Vec::new()) }
    }

    #[inline]
    pub fn take_frame(&self) -> Vec<Value> {
        self.frames.borrow_mut().pop().unwrap_or_default()
    }

    #[inline]
    pub fn give_frame(&self, mut frame: Vec<Value>) {
        frame.clear();
        let mut pool = self.frames.borrow_mut();
        if pool.len() < 256 {
            pool.push(frame);
        }
    }

    pub fn trap<T>(&self, span: Span, msg: impl Into<String>) -> R<T> {
        Err(self.mk_trap(span, msg))
    }

    pub fn mk_trap(&self, span: Span, msg: impl Into<String>) -> Unwind {
        Unwind::Trap(Box::new(Trap { msg: msg.into(), span, stack: Vec::new() }))
    }

    /// Called once per loop iteration and per call: every 4096 ticks it checks
    /// for cancellation and for the time limit of sandboxed code.
    #[inline]
    pub fn tick(&self, span: Span) -> R<()> {
        let t = self.ticks.get().wrapping_add(1);
        self.ticks.set(t);
        if t & 0xFFF == 0 {
            return self.tick_slow(span);
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn tick_slow(&self, span: Span) -> R<()> {
        if self.rt.cancel.load(AtomicOrdering::Relaxed) {
            return self.trap(span, "cancelled");
        }
        if let Some(d) = self.deadline.get() {
            if Instant::now() > d {
                return self.trap(span, "time limit exceeded (possible infinite loop)");
            }
        }
        Ok(())
    }

    /// Enter a function call: recursion guard and tick. Returns the depth to
    /// hand back to `leave`.
    #[inline]
    pub fn enter(&self, span: Span) -> R<u32> {
        let d = self.depth.get();
        if d >= MAX_DEPTH {
            return Err(self.too_deep(span));
        }
        self.depth.set(d + 1);
        if let Err(e) = self.tick(span) {
            self.depth.set(d);
            return Err(e);
        }
        Ok(d)
    }

    #[inline]
    pub fn leave(&self, d: u32) {
        self.depth.set(d);
    }

    #[cold]
    #[inline(never)]
    fn too_deep(&self, span: Span) -> Unwind {
        self.mk_trap(span, format!("recursion is deeper than {} calls (infinite recursion?)", MAX_DEPTH))
    }

    /// Add the stack-trace line of a call that a trap is unwinding through.
    #[cold]
    #[inline(never)]
    pub fn note_frame(&self, e: Unwind, fid: FnId, span: Span) -> Unwind {
        match e {
            Unwind::Trap(mut t) => {
                if t.stack.len() < 30 {
                    t.stack.push(format!("{} (called at {})", self.prog.fns[fid as usize].name, self.prog.sources.locate(span)));
                }
                Unwind::Trap(t)
            }
            other => other,
        }
    }

    #[inline]
    pub fn global(&self, g: u32) -> Value {
        self.rt.globals.read().unwrap()[g as usize].clone()
    }

    #[inline]
    pub fn set_global(&self, g: u32, v: Value) {
        self.rt.globals.write().unwrap()[g as usize] = v;
    }

    pub fn error_value(&self, msg: impl AsRef<str>, kind: &str) -> Value {
        Value::obj(self.prog.error_class, vec![Value::str(msg), Value::str(kind)])
    }

    /// `Err(Error(msg, kind))`
    pub fn err(&self, msg: impl AsRef<str>, kind: &str) -> Value {
        Value::err(self.error_value(msg, kind))
    }

    pub fn show(&self, v: &Value) -> String {
        display(v, &self.prog.meta, false)
    }

    pub fn repr(&self, v: &Value) -> String {
        display(v, &self.prog.meta, true)
    }

    /// Human-readable trap report with source excerpt and call stack.
    pub fn render_trap(&self, t: &Trap) -> String {
        let mut out = format!("trap: {}\n", t.msg);
        if let Some(f) = self.prog.sources.file(t.span.file) {
            if !(t.span.lo == 0 && t.span.hi == 0) {
                let (line, col) = f.line_col(t.span.lo);
                out.push_str(&format!("  --> {}:{}:{}\n", f.path, line, col));
                let text = f.line_text(line);
                out.push_str(&format!("{:>4} | {}\n", line, text));
                let (el, ec) = f.line_col(t.span.hi.max(t.span.lo));
                let width = if el == line && ec > col { ec - col } else { 1 };
                out.push_str(&format!("     | {}{}\n", " ".repeat(col - 1), "^".repeat(width)));
            }
        }
        for frame in &t.stack {
            out.push_str(&format!("  in {}\n", frame));
        }
        out
    }

    // ------------------------------------------------------------- calls

    /// Call a function. Returns its result and its final frame (the caller
    /// reads `mut` parameters back out of it).
    pub fn call(&self, fid: FnId, args: Vec<Value>, captures: &[Value], span: Span) -> R<(Value, Vec<Value>)> {
        let f = &self.prog.fns[fid as usize];
        if let Some(b) = f.builtin {
            let mut args = args;
            return Ok((self.call_builtin(b, &mut args, span)?, Vec::new()));
        }
        let d = self.enter(span)?;
        // Compiled ahead of time: run the machine code instead of walking the tree.
        if let Some(native) = f.native {
            let r = native(self, args, captures);
            self.leave(d);
            return match r {
                Ok(x) => Ok(x),
                Err(e) => Err(self.note_frame(e, fid, span)),
            };
        }
        let mut frame = args;
        frame.resize(f.nslots.max(frame.len() as u32) as usize, Value::None);
        for (slot, v) in f.capture_slots.iter().zip(captures.iter()) {
            frame[*slot as usize] = v.clone();
        }
        let r = self.exec_block(&f.body, &mut frame);
        self.leave(d);
        match r {
            Ok(Flow::Return(v)) => Ok((v, frame)),
            Ok(_) => Ok((Value::None, frame)),
            Err(Unwind::Return(v)) => Ok((v, frame)),
            Err(e) => Err(self.note_frame(e, fid, span)),
        }
    }

    pub fn call_value(&self, f: &Value, args: Vec<Value>, span: Span) -> R<Value> {
        match f {
            Value::Func(c) => Ok(self.call(c.func, args, &c.captures, span)?.0),
            other => self.trap(span, format!("cannot call a {}", other.type_name())),
        }
    }

    fn eval_args(&self, args: &[CExpr], fr: &mut Vec<Value>) -> R<Vec<Value>> {
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.eval(a, fr)?);
        }
        Ok(vals)
    }

    fn eval_call(&self, fid: FnId, args: &[CExpr], wbs: &[(u32, Place)], span: Span, fr: &mut Vec<Value>) -> R<Value> {
        let mut vals = self.take_frame();
        for a in args {
            vals.push(self.eval(a, fr)?);
        }
        if wbs.is_empty() {
            let (ret, frame) = self.call(fid, vals, &[], span)?;
            self.give_frame(frame);
            return Ok(ret);
        }
        // `mut` arguments: move the value out of the caller's place (so the
        // callee owns it uniquely and mutates in place), then move it back.
        let mut keysets = Vec::with_capacity(wbs.len());
        for (pi, place) in wbs {
            let keys = self.eval_keys(place, fr)?;
            let taken = self.with_place(place, &keys, place.path.len(), fr, |t| Ok(std::mem::replace(t, Value::None)))?;
            vals[*pi as usize] = taken;
            keysets.push(keys);
        }
        let (ret, mut frame) = self.call(fid, vals, &[], span)?;
        for ((pi, place), keys) in wbs.iter().zip(keysets.iter()) {
            let v = std::mem::replace(&mut frame[*pi as usize], Value::None);
            self.with_place(place, keys, place.path.len(), fr, |t| {
                *t = v;
                Ok(())
            })?;
        }
        self.give_frame(frame);
        Ok(ret)
    }

    /// The function that implements method `mi` of interface `iid` for this receiver.
    pub fn method_target(&self, iid: u32, mi: u32, recv: &Value, span: Span) -> R<FnId> {
        let iface = &self.prog.meta.ifaces[iid as usize];
        let table = match recv {
            Value::Obj(o) => iface.class_impls.get(o.class as usize),
            Value::Enum(e) => iface.enum_impls.get(e.enum_id as usize),
            _ => None,
        };
        match table.and_then(|t| t.as_ref()).and_then(|fns| fns.get(mi as usize)) {
            Some(fid) => Ok(*fid),
            None => {
                let method = iface.methods.get(mi as usize).map(|m| m.name.as_str()).unwrap_or("?");
                self.trap(span, format!("this {} does not provide `{}.{}`", recv.type_name(), iface.name, method))
            }
        }
    }

    /// Call a method through an interface: like `eval_call`, but the function is chosen by the
    /// class (or enum) of the receiver, which is the first argument.
    fn eval_method(&self, iid: u32, mi: u32, args: &[CExpr], wbs: &[(u32, Place)], span: Span, fr: &mut Vec<Value>) -> R<Value> {
        let mut vals = self.take_frame();
        for a in args {
            vals.push(self.eval(a, fr)?);
        }
        let mut keysets = Vec::with_capacity(wbs.len());
        for (pi, place) in wbs {
            let keys = self.eval_keys(place, fr)?;
            let taken = self.with_place(place, &keys, place.path.len(), fr, |t| Ok(std::mem::replace(t, Value::None)))?;
            vals[*pi as usize] = taken;
            keysets.push(keys);
        }
        let fid = match vals.first() {
            Some(recv) => self.method_target(iid, mi, recv, span)?,
            None => return self.trap(span, "interface call without a receiver"),
        };
        let (ret, mut frame) = self.call(fid, vals, &[], span)?;
        for ((pi, place), keys) in wbs.iter().zip(keysets.iter()) {
            let v = std::mem::replace(&mut frame[*pi as usize], Value::None);
            self.with_place(place, keys, place.path.len(), fr, |t| {
                *t = v;
                Ok(())
            })?;
        }
        self.give_frame(frame);
        Ok(ret)
    }

    // ------------------------------------------------------------ places

    fn eval_keys(&self, place: &Place, fr: &mut Vec<Value>) -> R<Vec<Value>> {
        let mut keys = Vec::with_capacity(place.path.len());
        for step in &place.path {
            keys.push(match step {
                Step::Field(_) => Value::None,
                Step::Index(e, _) => self.eval(e, fr)?,
            });
        }
        Ok(keys)
    }

    /// One step into an object field, for in-place mutation.
    #[inline]
    pub fn nav_field<'v>(&self, cur: &'v mut Value, i: u32) -> R<&'v mut Value> {
        match cur {
            Value::Obj(o) => Ok(&mut Arc::make_mut(o).fields[i as usize]),
            other => self.trap(Span::default(), format!("cannot access a field of {}", other.type_name())),
        }
    }

    /// One step into a list element or dict entry, for in-place mutation.
    pub fn nav_index<'v>(&self, cur: &'v mut Value, key: &Value, span: Span) -> R<&'v mut Value> {
        match cur {
            Value::List(v) => {
                let len = v.len();
                match norm_index(key.as_int(), len) {
                    Some(i) => Ok(&mut Arc::make_mut(v)[i]),
                    None => self.trap(span, format!("index {} is out of range for a list of length {}", key.as_int(), len)),
                }
            }
            Value::Dict(d) => match Arc::make_mut(d).get_mut(key) {
                Some(x) => Ok(x),
                None => self.trap(span, format!("key {} is not in the dict", self.repr(key))),
            },
            other => self.trap(span, format!("cannot index into {}", other.type_name())),
        }
    }

    fn navigate<'v>(&self, root: &'v mut Value, path: &[Step], keys: &[Value]) -> R<&'v mut Value> {
        let mut cur = root;
        for (step, key) in path.iter().zip(keys.iter()) {
            cur = match step {
                Step::Field(i) => self.nav_field(cur, *i)?,
                Step::Index(_, span) => self.nav_index(cur, key, *span)?,
            };
        }
        Ok(cur)
    }

    /// `parent.field = v`
    pub fn store_field(&self, parent: &mut Value, i: u32, v: Value, span: Span) -> R<()> {
        match parent {
            Value::Obj(o) => {
                Arc::make_mut(o).fields[i as usize] = v;
                Ok(())
            }
            other => self.trap(span, format!("cannot assign into {}", other.type_name())),
        }
    }

    /// `parent[key] = v`
    pub fn store_index(&self, parent: &mut Value, key: Value, v: Value, span: Span) -> R<()> {
        match parent {
            Value::List(list) => {
                let len = list.len();
                match norm_index(key.as_int(), len) {
                    Some(i) => {
                        Arc::make_mut(list)[i] = v;
                        Ok(())
                    }
                    None => self.trap(span, format!("index {} is out of range for a list of length {}", key.as_int(), len)),
                }
            }
            Value::Dict(d) => {
                Arc::make_mut(d).insert(key, v);
                Ok(())
            }
            other => self.trap(span, format!("cannot assign into {}", other.type_name())),
        }
    }

    /// `del target[k]`
    pub fn del_from(&self, target: &mut Value, k: &Value, span: Span) -> R<()> {
        match target {
            Value::Dict(d) => match Arc::make_mut(d).remove(k) {
                Some(_) => Ok(()),
                None => self.trap(span, format!("key {} is not in the dict", self.repr(k))),
            },
            Value::List(v) => {
                let len = v.len();
                match norm_index(k.as_int(), len) {
                    Some(i) => {
                        Arc::make_mut(v).remove(i);
                        Ok(())
                    }
                    None => self.trap(span, format!("index {} is out of range for a list of length {}", k.as_int(), len)),
                }
            }
            other => self.trap(span, format!("cannot delete from {}", other.type_name())),
        }
    }

    /// `base[lo:hi:step]`
    pub fn slice(&self, base: &Value, lo: Option<i64>, hi: Option<i64>, step: Option<i64>, span: Span) -> R<Value> {
        let step = step.unwrap_or(1);
        if step == 0 {
            return self.trap(span, "slice step must not be zero");
        }
        Ok(match base {
            Value::List(items) => {
                if step == 1 {
                    let idx = slice_range(items.len(), lo, hi, 1);
                    match (idx.first(), idx.last()) {
                        (Some(&s), Some(&e)) => Value::list(items[s..=e].to_vec()),
                        _ => Value::list(Vec::new()),
                    }
                } else {
                    Value::list(slice_range(items.len(), lo, hi, step).into_iter().map(|i| items[i].clone()).collect())
                }
            }
            Value::Str(s) => {
                if s.is_ascii() && step == 1 {
                    let idx = slice_range(s.len(), lo, hi, 1);
                    match (idx.first(), idx.last()) {
                        (Some(&st), Some(&en)) => Value::str(&s[st..=en]),
                        _ => Value::str(""),
                    }
                } else {
                    let chars: Vec<char> = s.chars().collect();
                    let out: String = slice_range(chars.len(), lo, hi, step).into_iter().map(|i| chars[i]).collect();
                    Value::str(out)
                }
            }
            other => return self.trap(span, format!("cannot slice {}", other.type_name())),
        })
    }

    /// Append one interpolated f-string part to `out`.
    pub fn fstr_part(&self, out: &mut String, v: &Value, repr: bool, spec: Option<&FmtSpec>) -> R<()> {
        match spec {
            Some(fs) => match format_value(v, fs, &self.prog.meta, repr) {
                Ok(s) => out.push_str(&s),
                Err(msg) => return self.trap(Span::default(), format!("format error: {}", msg)),
            },
            None => out.push_str(&display(v, &self.prog.meta, repr)),
        }
        Ok(())
    }

    #[cold]
    pub fn assert_fail(&self, msg: Option<Value>, span: Span, src: &str) -> Unwind {
        let m = match msg {
            Some(v) => self.show(&v),
            None => String::new(),
        };
        let text = if m.is_empty() { format!("assertion failed: {}", src) } else { format!("assertion failed: {} ({})", m, src) };
        self.mk_trap(span, text)
    }

    #[cold]
    pub fn no_case(&self, v: &Value, span: Span) -> Unwind {
        self.mk_trap(span, format!("no `case` matched the value {}", self.repr(v)))
    }

    #[cold]
    pub fn unpack_fail(&self, v: &Value, span: Span) -> Unwind {
        self.mk_trap(span, format!("cannot unpack {}", self.repr(v)))
    }

    /// Unary minus.
    pub fn neg(&self, v: Value, span: Span) -> R<Value> {
        Ok(match v {
            Value::Int(i) => match i.checked_neg() {
                Some(n) => Value::Int(n),
                None => return self.trap(span, "integer overflow"),
            },
            Value::Float(f) => Value::Float(-f),
            other => other,
        })
    }

    /// `json.parse(text, T)`
    pub fn decode_text(&self, text: &Value, ty: &crate::types::Type) -> Value {
        match Json::parse(text.as_str()) {
            Ok(j) => match decode(&j, ty, &self.prog, "$") {
                Ok(v) => Value::ok(v),
                Err(msg) => self.err(msg, "decode"),
            },
            Err(msg) => self.err(msg, "json"),
        }
    }

    /// Run `f` on the location reached by following the first `upto` steps of `place`.
    fn with_place<T>(&self, place: &Place, keys: &[Value], upto: usize, fr: &mut Vec<Value>, f: impl FnOnce(&mut Value) -> R<T>) -> R<T> {
        match place.root {
            Root::Local(s) => {
                let target = self.navigate(&mut fr[s as usize], &place.path[..upto], &keys[..upto])?;
                f(target)
            }
            Root::Global(g) => {
                let mut globals = self.rt.globals.write().unwrap();
                let target = self.navigate(&mut globals[g as usize], &place.path[..upto], &keys[..upto])?;
                f(target)
            }
        }
    }

    fn store(&self, root: Root, v: Value, fr: &mut [Value]) {
        match root {
            Root::Local(s) => fr[s as usize] = v,
            Root::Global(g) => self.rt.globals.write().unwrap()[g as usize] = v,
        }
    }

    fn load(&self, root: Root, fr: &[Value]) -> Value {
        match root {
            Root::Local(s) => fr[s as usize].clone(),
            Root::Global(g) => self.rt.globals.read().unwrap()[g as usize].clone(),
        }
    }

    // -------------------------------------------------------- statements

    pub fn exec_block(&self, stmts: &[CStmt], fr: &mut Vec<Value>) -> R<Flow> {
        for s in stmts {
            match self.exec(s, fr)? {
                Flow::Next => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::Next)
    }

    /// The statements that dominate running time are handled here; everything
    /// else lives in `exec_slow` so this function's stack frame stays small.
    #[inline]
    fn exec(&self, s: &CStmt, fr: &mut Vec<Value>) -> R<Flow> {
        match s {
            CStmt::Expr(e) => {
                self.eval(e, fr)?;
                Ok(Flow::Next)
            }
            CStmt::Store(Root::Local(slot), e) => {
                let v = self.eval(e, fr)?;
                fr[*slot as usize] = v;
                Ok(Flow::Next)
            }
            CStmt::If(c, a, b) => {
                if self.eval(c, fr)?.as_bool() {
                    self.exec_block(a, fr)
                } else {
                    self.exec_block(b, fr)
                }
            }
            CStmt::Return(Some(e)) => Ok(Flow::Return(self.eval(e, fr)?)),
            _ => self.exec_slow(s, fr),
        }
    }

    #[inline(never)]
    fn exec_slow(&self, s: &CStmt, fr: &mut Vec<Value>) -> R<Flow> {
        match s {
            CStmt::Expr(e) => {
                self.eval(e, fr)?;
            }
            CStmt::Store(root, e) => {
                let v = self.eval(e, fr)?;
                self.store(*root, v, fr);
            }
            CStmt::StorePlace(place, value, span) => {
                let v = self.eval(value, fr)?;
                let keys = self.eval_keys(place, fr)?;
                let n = place.path.len();
                if n == 0 {
                    self.store(place.root, v, fr);
                } else {
                    let last = &place.path[n - 1];
                    let key = keys[n - 1].clone();
                    let span = *span;
                    self.with_place(place, &keys, n - 1, fr, |parent| match last {
                        Step::Field(i) => self.store_field(parent, *i, v, span),
                        Step::Index(..) => self.store_index(parent, key, v, span),
                    })?;
                }
            }
            CStmt::Unpack(pat, e, span) => {
                let v = self.eval(e, fr)?;
                if !self.match_pat(pat, &v, fr) {
                    return Err(self.unpack_fail(&v, *span));
                }
            }
            CStmt::If(c, a, b) => {
                return if self.eval(c, fr)?.as_bool() { self.exec_block(a, fr) } else { self.exec_block(b, fr) };
            }
            CStmt::While(c, body) => loop {
                self.tick(Span::default())?;
                if !self.eval(c, fr)?.as_bool() {
                    break;
                }
                match self.exec_block(body, fr)? {
                    Flow::Break => break,
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    _ => {}
                }
            },
            CStmt::ForRange { var, start, stop, step, body, span } => {
                let start = self.eval(start, fr)?.as_int();
                let stop = self.eval(stop, fr)?.as_int();
                let step = self.eval(step, fr)?.as_int();
                if step == 0 {
                    return self.trap(*span, "range() step must not be zero");
                }
                let mut i = start;
                while (step > 0 && i < stop) || (step < 0 && i > stop) {
                    self.tick(*span)?;
                    self.store(*var, Value::Int(i), fr);
                    match self.exec_block(body, fr)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                    i = match i.checked_add(step) {
                        Some(n) => n,
                        None => break,
                    };
                }
            }
            CStmt::ForEach { pat, iter, body, span } => {
                let it = self.eval(iter, fr)?;
                let items = self.iter_items(&it);
                for item in items.iter() {
                    self.tick(*span)?;
                    match pat {
                        CPat::Bind(root) => self.store(*root, item.clone(), fr),
                        other => {
                            if !self.match_pat(other, item, fr) {
                                return Err(self.unpack_fail(item, *span));
                            }
                        }
                    }
                    match self.exec_block(body, fr)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                }
            }
            CStmt::ForEachMut { var, place, body, span } => {
                let keys = self.eval_keys(place, fr)?;
                let n = place.path.len();
                let mut i = 0usize;
                loop {
                    self.tick(*span)?;
                    // Move element i out of the list, run the body on it, move it back.
                    let elem = self.with_place(place, &keys, n, fr, |t| match t {
                        Value::List(v) if i < v.len() => Ok(Some(std::mem::replace(&mut Arc::make_mut(v)[i], Value::None))),
                        _ => Ok(None),
                    })?;
                    let Some(elem) = elem else { break };
                    self.store(*var, elem, fr);
                    let flow = self.exec_block(body, fr);
                    let cur = self.load(*var, fr);
                    self.with_place(place, &keys, n, fr, |t| {
                        if let Value::List(v) = t {
                            if i < v.len() {
                                Arc::make_mut(v)[i] = cur;
                            }
                        }
                        Ok(())
                    })?;
                    match flow? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                    i += 1;
                }
            }
            CStmt::Return(e) => {
                let v = match e {
                    Some(e) => self.eval(e, fr)?,
                    None => Value::None,
                };
                return Ok(Flow::Return(v));
            }
            CStmt::Break => return Ok(Flow::Break),
            CStmt::Continue => return Ok(Flow::Continue),
            CStmt::Assert(c, msg, span, src) => {
                if !self.eval(c, fr)?.as_bool() {
                    let m = match msg {
                        Some(m) => Some(self.eval(m, fr)?),
                        None => None,
                    };
                    return Err(self.assert_fail(m, *span, src));
                }
            }
            CStmt::Match(subject, arms, span) => {
                let v = self.eval(subject, fr)?;
                for arm in arms {
                    if self.match_pat(&arm.pat, &v, fr) {
                        if let Some(g) = &arm.guard {
                            if !self.eval(g, fr)?.as_bool() {
                                continue;
                            }
                        }
                        return self.exec_block(&arm.body, fr);
                    }
                }
                return Err(self.no_case(&v, *span));
            }
            CStmt::Del(place, key, span) => {
                let k = self.eval(key, fr)?;
                let keys = self.eval_keys(place, fr)?;
                let span = *span;
                self.with_place(place, &keys, place.path.len(), fr, |t| self.del_from(t, &k, span))?;
            }
        }
        Ok(Flow::Next)
    }

    pub fn match_pat(&self, p: &CPat, v: &Value, fr: &mut Vec<Value>) -> bool {
        match p {
            CPat::Wild => true,
            CPat::Bind(root) => {
                self.store(*root, v.clone(), fr);
                true
            }
            CPat::BindSome(root) => {
                if v.is_none() {
                    return false;
                }
                self.store(*root, v.clone(), fr);
                true
            }
            CPat::Lit(l) => l == v,
            CPat::IsNone => v.is_none(),
            CPat::Variant(vi, subs) => match v {
                Value::Enum(e) if e.variant == *vi => subs.iter().zip(e.fields.iter()).all(|(sp, fv)| self.match_pat(sp, fv, fr)),
                _ => false,
            },
            CPat::Ok(sub) => match v {
                Value::Ok(inner) => self.match_pat(sub, inner, fr),
                _ => false,
            },
            CPat::Err(sub) => match v {
                Value::Err(inner) => self.match_pat(sub, inner, fr),
                _ => false,
            },
            CPat::Tuple(subs) => match v {
                Value::Tuple(items) | Value::List(items) if items.len() == subs.len() => subs.iter().zip(items.iter()).all(|(sp, iv)| self.match_pat(sp, iv, fr)),
                _ => false,
            },
            CPat::Or(alts) => alts.iter().any(|a| self.match_pat(a, v, fr)),
        }
    }

    /// The elements produced by iterating a value.
    pub fn iter_items(&self, v: &Value) -> Arc<Vec<Value>> {
        match v {
            Value::List(items) | Value::Tuple(items) => items.clone(),
            Value::Str(s) => Arc::new(s.chars().map(|c| Value::str(c.to_string())).collect()),
            Value::Dict(d) | Value::Set(d) => Arc::new(d.keys().cloned().collect()),
            _ => Arc::new(Vec::new()),
        }
    }

    // ------------------------------------------------------- expressions

    /// Hot expression forms, with fast paths for integer and float arithmetic.
    /// Rare forms are in `eval_slow`, keeping this function's stack frame small
    /// (it recurses for every nested expression).
    pub fn eval(&self, e: &CExpr, fr: &mut Vec<Value>) -> R<Value> {
        match e {
            CExpr::Const(v) => Ok(v.clone()),
            CExpr::Local(s) => Ok(fr[*s as usize].clone()),
            CExpr::Bin(op, a, b, span) => {
                // Integer arithmetic on locals and constants: no clones, no calls.
                if let (Some(x), Some(y)) = (int_operand(a, fr), int_operand(b, fr)) {
                    let fast = match op {
                        BinOp::Add => x.checked_add(y),
                        BinOp::Sub => x.checked_sub(y),
                        BinOp::Mul => x.checked_mul(y),
                        BinOp::Mod if y != 0 => py_mod(x, y),
                        BinOp::FloorDiv if y != 0 => floor_div(x, y),
                        _ => None,
                    };
                    if let Some(v) = fast {
                        return Ok(Value::Int(v));
                    }
                }
                let l = self.eval(a, fr)?;
                let r = self.eval(b, fr)?;
                match (&l, &r) {
                    (Value::Int(x), Value::Int(y)) => {
                        let fast = match op {
                            BinOp::Add => x.checked_add(*y),
                            BinOp::Sub => x.checked_sub(*y),
                            BinOp::Mul => x.checked_mul(*y),
                            _ => None,
                        };
                        if let Some(v) = fast {
                            return Ok(Value::Int(v));
                        }
                    }
                    (Value::Float(x), Value::Float(y)) => match op {
                        BinOp::Add => return Ok(Value::Float(x + y)),
                        BinOp::Sub => return Ok(Value::Float(x - y)),
                        BinOp::Mul => return Ok(Value::Float(x * y)),
                        _ => {}
                    },
                    _ => {}
                }
                self.binary(*op, l, r, *span)
            }
            CExpr::Cmp(op, a, b) => {
                if let (Some(x), Some(y)) = (int_operand(a, fr), int_operand(b, fr)) {
                    let v = match op {
                        CmpOp::Eq => x == y,
                        CmpOp::Ne => x != y,
                        CmpOp::Lt => x < y,
                        CmpOp::Le => x <= y,
                        CmpOp::Gt => x > y,
                        _ => x >= y,
                    };
                    if !matches!(op, CmpOp::In | CmpOp::NotIn | CmpOp::Is | CmpOp::IsNot) {
                        return Ok(Value::Bool(v));
                    }
                }
                let l = self.eval(a, fr)?;
                let r = self.eval(b, fr)?;
                if let (Value::Int(x), Value::Int(y)) = (&l, &r) {
                    let v = match op {
                        CmpOp::Eq => x == y,
                        CmpOp::Ne => x != y,
                        CmpOp::Lt => x < y,
                        CmpOp::Le => x <= y,
                        CmpOp::Gt => x > y,
                        CmpOp::Ge => x >= y,
                        _ => compare_vals(*op, &l, &r),
                    };
                    return Ok(Value::Bool(v));
                }
                Ok(Value::Bool(compare_vals(*op, &l, &r)))
            }
            CExpr::And(a, b) => {
                if self.eval(a, fr)?.as_bool() {
                    self.eval(b, fr)
                } else {
                    Ok(Value::Bool(false))
                }
            }
            CExpr::Or(a, b) => {
                if self.eval(a, fr)?.as_bool() {
                    Ok(Value::Bool(true))
                } else {
                    self.eval(b, fr)
                }
            }
            CExpr::Not(a) => Ok(Value::Bool(!self.eval(a, fr)?.as_bool())),
            CExpr::Call(fid, args, wbs, span) => self.eval_call(*fid, args, wbs, *span, fr),
            CExpr::CallBuiltin(b, args, span) => {
                let mut vals = self.take_frame();
                for a in args {
                    vals.push(self.eval(a, fr)?);
                }
                let r = self.call_builtin(*b, &mut vals, *span);
                self.give_frame(vals);
                r
            }
            CExpr::Field(o, i) => match self.eval(o, fr)? {
                Value::Obj(obj) => Ok(obj.fields[*i as usize].clone()),
                _ => Ok(Value::None),
            },
            CExpr::Index(o, i, span) => {
                let c = self.eval(o, fr)?;
                let k = self.eval(i, fr)?;
                self.index(&c, &k, *span)
            }
            _ => self.eval_slow(e, fr),
        }
    }

    #[inline(never)]
    fn eval_slow(&self, e: &CExpr, fr: &mut Vec<Value>) -> R<Value> {
        Ok(match e {
            CExpr::Const(v) => v.clone(),
            CExpr::Local(s) => fr[*s as usize].clone(),
            CExpr::Global(g) => self.rt.globals.read().unwrap()[*g as usize].clone(),
            CExpr::Tee(s, inner) => {
                let v = self.eval(inner, fr)?;
                fr[*s as usize] = v.clone();
                v
            }
            CExpr::Bin(op, a, b, span) => {
                let l = self.eval(a, fr)?;
                let r = self.eval(b, fr)?;
                self.binary(*op, l, r, *span)?
            }
            CExpr::Neg(a, span) => {
                let v = self.eval(a, fr)?;
                self.neg(v, *span)?
            }
            CExpr::Invert(a) => Value::Int(!self.eval(a, fr)?.as_int()),
            CExpr::Cmp(op, a, b) => {
                let l = self.eval(a, fr)?;
                let r = self.eval(b, fr)?;
                Value::Bool(compare_vals(*op, &l, &r))
            }
            CExpr::In(item, container, negated) => {
                let i = self.eval(item, fr)?;
                let c = self.eval(container, fr)?;
                Value::Bool(contains(&c, &i) != *negated)
            }
            CExpr::And(a, b) => {
                if self.eval(a, fr)?.as_bool() {
                    self.eval(b, fr)?
                } else {
                    Value::Bool(false)
                }
            }
            CExpr::Or(a, b) => {
                if self.eval(a, fr)?.as_bool() {
                    Value::Bool(true)
                } else {
                    self.eval(b, fr)?
                }
            }
            CExpr::Not(a) => Value::Bool(!self.eval(a, fr)?.as_bool()),
            CExpr::Truthy(a) => Value::Bool(self.eval(a, fr)?.truthy()),
            CExpr::OrElse(a, b) => {
                let v = self.eval(a, fr)?;
                if v.truthy() {
                    v
                } else {
                    self.eval(b, fr)?
                }
            }
            CExpr::Coalesce(a, b) => {
                let v = self.eval(a, fr)?;
                if v.is_none() {
                    self.eval(b, fr)?
                } else {
                    v
                }
            }
            CExpr::IfExp(c, a, b) => {
                if self.eval(c, fr)?.as_bool() {
                    self.eval(a, fr)?
                } else {
                    self.eval(b, fr)?
                }
            }
            CExpr::Call(fid, args, wbs, span) => self.eval_call(*fid, args, wbs, *span, fr)?,
            CExpr::CallMethod(iid, mi, args, wbs, span) => self.eval_method(*iid, *mi, args, wbs, *span, fr)?,
            CExpr::CallBuiltin(b, args, span) => {
                let mut vals = self.eval_args(args, fr)?;
                self.call_builtin(*b, &mut vals, *span)?
            }
            CExpr::CallBuiltinMut(b, place, args, span) => {
                let vals = self.eval_args(args, fr)?;
                let keys = self.eval_keys(place, fr)?;
                self.with_place(place, &keys, place.path.len(), fr, |t| self.call_builtin_mut(*b, t, vals, *span))?
            }
            CExpr::CallValue(f, args, span) => {
                let fv = self.eval(f, fr)?;
                let vals = self.eval_args(args, fr)?;
                self.call_value(&fv, vals, *span)?
            }
            CExpr::CallGoal(gid, args, span) => {
                let vals = self.eval_args(args, fr)?;
                crate::goal::call_goal(self, *gid as usize, vals, *span)?
            }
            CExpr::Closure(fid, caps) => {
                let captures = self.eval_args(caps, fr)?;
                Value::Func(Arc::new(Closure { func: *fid, captures }))
            }
            CExpr::New(cid, args) => Value::obj(*cid, self.eval_args(args, fr)?),
            CExpr::Variant(eid, vi, args) => {
                let fields = self.eval_args(args, fr)?;
                Value::Enum(Arc::new(EnumVal { enum_id: *eid, variant: *vi, fields }))
            }
            CExpr::Field(o, i) => match self.eval(o, fr)? {
                Value::Obj(obj) => obj.fields[*i as usize].clone(),
                _ => Value::None,
            },
            CExpr::Index(o, i, span) => {
                let c = self.eval(o, fr)?;
                let k = self.eval(i, fr)?;
                self.index(&c, &k, *span)?
            }
            CExpr::Slice(o, a, b, c, span) => {
                let base = self.eval(o, fr)?;
                let bound = |x: &Option<Box<CExpr>>, fr: &mut Vec<Value>| -> R<Option<i64>> {
                    match x {
                        Some(e) => Ok(Some(self.eval(e, fr)?.as_int())),
                        None => Ok(None),
                    }
                };
                let lo = bound(a, fr)?;
                let hi = bound(b, fr)?;
                let step = bound(c, fr)?;
                self.slice(&base, lo, hi, step, *span)?
            }
            CExpr::List(items) => Value::list(self.eval_args(items, fr)?),
            CExpr::Tuple(items) => Value::tuple(self.eval_args(items, fr)?),
            CExpr::Set(items) => Value::set(Dict::from_keys(self.eval_args(items, fr)?)),
            CExpr::Dict(pairs) => {
                let mut d = Dict::new();
                for (k, v) in pairs {
                    let kv = self.eval(k, fr)?;
                    let vv = self.eval(v, fr)?;
                    d.insert(kv, vv);
                }
                Value::dict(d)
            }
            CExpr::Comp(c) => self.eval_comp(c, fr)?,
            CExpr::FStr(parts) => {
                let mut out = String::new();
                for p in parts {
                    match p {
                        FPartC::Lit(s) => out.push_str(s),
                        FPartC::Expr(e, repr, spec) => {
                            let v = self.eval(e, fr)?;
                            self.fstr_part(&mut out, &v, *repr, spec.as_ref())?;
                        }
                    }
                }
                Value::str(out)
            }
            CExpr::MkOk(a) => Value::ok(self.eval(a, fr)?),
            CExpr::MkErr(a) => Value::err(self.eval(a, fr)?),
            CExpr::Try(a, kind) => match (self.eval(a, fr)?, kind) {
                (Value::Ok(v), TryKind::Result) => (*v).clone(),
                (Value::Err(e), TryKind::Result) => return Err(Unwind::Return(Value::Err(e))),
                (Value::None, TryKind::Option) => return Err(Unwind::Return(Value::None)),
                (v, _) => v,
            },
            CExpr::ToFloat(a) => match self.eval(a, fr)? {
                Value::Int(i) => Value::Float(i as f64),
                other => other,
            },
            CExpr::Decode(text, ty, _) => {
                let t = self.eval(text, fr)?;
                self.decode_text(&t, ty)
            }
            CExpr::Spawn(inner, span) => self.spawn(inner, fr, *span)?,
            CExpr::Await(t, span) => {
                let v = self.eval(t, fr)?;
                self.await_value(&v, *span)?
            }
        })
    }

    fn eval_comp(&self, c: &Comp, fr: &mut Vec<Value>) -> R<Value> {
        let mut list: Vec<Value> = Vec::new();
        let mut dict = Dict::new();
        self.comp_rec(c, 0, fr, &mut list, &mut dict)?;
        Ok(match c.kind {
            CompKind::List => Value::list(list),
            CompKind::Set => Value::set(dict),
            CompKind::Dict => Value::dict(dict),
        })
    }

    fn comp_rec(&self, c: &Comp, ci: usize, fr: &mut Vec<Value>, list: &mut Vec<Value>, dict: &mut Dict) -> R<()> {
        if ci == c.clauses.len() {
            let v = self.eval(&c.elt, fr)?;
            match c.kind {
                CompKind::List => list.push(v),
                CompKind::Set => {
                    dict.insert(v, Value::None);
                }
                CompKind::Dict => {
                    let val = match &c.val {
                        Some(e) => self.eval(e, fr)?,
                        None => Value::None,
                    };
                    dict.insert(v, val);
                }
            }
            return Ok(());
        }
        let clause = &c.clauses[ci];
        let it = self.eval(&clause.iter, fr)?;
        let items = self.iter_items(&it);
        'items: for item in items.iter() {
            self.tick(Span::default())?;
            if !self.match_pat(&clause.pat, item, fr) {
                continue;
            }
            for cond in &clause.conds {
                if !self.eval(cond, fr)?.as_bool() {
                    continue 'items;
                }
            }
            self.comp_rec(c, ci + 1, fr, list, dict)?;
        }
        Ok(())
    }

    #[inline(never)]
    pub fn index(&self, c: &Value, k: &Value, span: Span) -> R<Value> {
        match c {
            Value::List(items) | Value::Tuple(items) => match k {
                Value::Int(i) => match norm_index(*i, items.len()) {
                    Some(j) => Ok(items[j].clone()),
                    None => self.trap(span, format!("index {} is out of range for a {} of length {}", i, c.type_name(), items.len())),
                },
                other => self.trap(span, format!("list index must be an int, got {}", other.type_name())),
            },
            Value::Str(s) => {
                let i = k.as_int();
                if s.is_ascii() {
                    return match norm_index(i, s.len()) {
                        Some(j) => Ok(Value::str(&s[j..j + 1])),
                        None => self.trap(span, format!("index {} is out of range for a str of length {}", i, s.len())),
                    };
                }
                let n = s.chars().count();
                match norm_index(i, n) {
                    Some(j) => Ok(Value::str(s.chars().nth(j).map(|c| c.to_string()).unwrap_or_default())),
                    None => self.trap(span, format!("index {} is out of range for a str of length {}", i, n)),
                }
            }
            Value::Dict(d) => match d.get(k) {
                Some(v) => Ok(v.clone()),
                None => self.trap(span, format!("key {} is not in the dict (use `.get(key)` when a key may be missing)", self.repr(k))),
            },
            other => self.trap(span, format!("cannot index into {}", other.type_name())),
        }
    }

    fn overflow(&self, span: Span) -> Unwind {
        self.mk_trap(span, "integer overflow (Iris `int` is 64-bit; use `float` for larger magnitudes)")
    }

    #[inline(never)]
    pub fn binary(&self, op: BinOp, l: Value, r: Value, span: Span) -> R<Value> {
        use BinOp::*;
        Ok(match (op, &l, &r) {
            (Add, Value::Int(a), Value::Int(b)) => Value::Int(a.checked_add(*b).ok_or_else(|| self.overflow(span))?),
            (Sub, Value::Int(a), Value::Int(b)) => Value::Int(a.checked_sub(*b).ok_or_else(|| self.overflow(span))?),
            (Mul, Value::Int(a), Value::Int(b)) => Value::Int(a.checked_mul(*b).ok_or_else(|| self.overflow(span))?),
            (FloorDiv, Value::Int(a), Value::Int(b)) => {
                if *b == 0 {
                    return self.trap(span, "integer division by zero");
                }
                Value::Int(floor_div(*a, *b).ok_or_else(|| self.overflow(span))?)
            }
            (Mod, Value::Int(a), Value::Int(b)) => {
                if *b == 0 {
                    return self.trap(span, "integer modulo by zero");
                }
                Value::Int(py_mod(*a, *b).ok_or_else(|| self.overflow(span))?)
            }
            (Pow, Value::Int(a), Value::Int(b)) => {
                if *b < 0 {
                    return self.trap(span, "negative exponent on an int (use a float base: `2.0 ** -1`)");
                }
                let exp = u32::try_from(*b).map_err(|_| self.overflow(span))?;
                Value::Int(a.checked_pow(exp).ok_or_else(|| self.overflow(span))?)
            }
            (Div, Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
                let (a, b) = (l.as_float(), r.as_float());
                if b == 0.0 {
                    return self.trap(span, "division by zero");
                }
                Value::Float(a / b)
            }
            (Add | Sub | Mul | FloorDiv | Mod | Pow, Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
                let (a, b) = (l.as_float(), r.as_float());
                Value::Float(match op {
                    Add => a + b,
                    Sub => a - b,
                    Mul => a * b,
                    FloorDiv => {
                        if b == 0.0 {
                            return self.trap(span, "division by zero");
                        }
                        (a / b).floor()
                    }
                    Mod => {
                        if b == 0.0 {
                            return self.trap(span, "modulo by zero");
                        }
                        a - b * (a / b).floor()
                    }
                    _ => a.powf(b),
                })
            }
            (Add, Value::Str(a), Value::Str(b)) => {
                let mut s = String::with_capacity(a.len() + b.len());
                s.push_str(a);
                s.push_str(b);
                Value::str(s)
            }
            (Add, Value::List(a), Value::List(b)) => {
                let mut v = Vec::with_capacity(a.len() + b.len());
                v.extend(a.iter().cloned());
                v.extend(b.iter().cloned());
                Value::list(v)
            }
            (Add, Value::Tuple(a), Value::Tuple(b)) => {
                let mut v = a.to_vec();
                v.extend(b.iter().cloned());
                Value::tuple(v)
            }
            (Mul, Value::Str(a), Value::Int(n)) => Value::str(a.repeat((*n).max(0) as usize)),
            (Mul, Value::List(a), Value::Int(n)) => {
                let mut v = Vec::new();
                for _ in 0..(*n).max(0) {
                    v.extend(a.iter().cloned());
                }
                Value::list(v)
            }
            (BitAnd, Value::Int(a), Value::Int(b)) => Value::Int(a & b),
            (BitOr, Value::Int(a), Value::Int(b)) => Value::Int(a | b),
            (BitXor, Value::Int(a), Value::Int(b)) => Value::Int(a ^ b),
            (Shl, Value::Int(a), Value::Int(b)) => {
                if *b < 0 || *b >= 64 {
                    return self.trap(span, "shift amount must be between 0 and 63");
                }
                Value::Int(a.checked_mul(1i64.checked_shl(*b as u32).ok_or_else(|| self.overflow(span))?).ok_or_else(|| self.overflow(span))?)
            }
            (Shr, Value::Int(a), Value::Int(b)) => {
                if *b < 0 {
                    return self.trap(span, "shift amount must not be negative");
                }
                Value::Int(if *b >= 64 { if *a < 0 { -1 } else { 0 } } else { a >> b })
            }
            (BitAnd, Value::Bool(a), Value::Bool(b)) => Value::Bool(*a & *b),
            (BitOr, Value::Bool(a), Value::Bool(b)) => Value::Bool(*a | *b),
            (BitXor, Value::Bool(a), Value::Bool(b)) => Value::Bool(*a ^ *b),
            (BitOr, Value::Set(a), Value::Set(b)) => {
                let mut d = (**a).clone();
                for k in b.keys() {
                    d.insert(k.clone(), Value::None);
                }
                Value::set(d)
            }
            (BitAnd, Value::Set(a), Value::Set(b)) => Value::set(Dict::from_keys(a.keys().filter(|k| b.contains(k)).cloned())),
            (Sub, Value::Set(a), Value::Set(b)) => Value::set(Dict::from_keys(a.keys().filter(|k| !b.contains(k)).cloned())),
            (BitXor, Value::Set(a), Value::Set(b)) => {
                let mut d = Dict::from_keys(a.keys().filter(|k| !b.contains(k)).cloned());
                for k in b.keys().filter(|k| !a.contains(k)) {
                    d.insert(k.clone(), Value::None);
                }
                Value::set(d)
            }
            (BitOr, Value::Dict(a), Value::Dict(b)) => {
                let mut d = (**a).clone();
                for (k, v) in b.iter() {
                    d.insert(k.clone(), v.clone());
                }
                Value::dict(d)
            }
            _ => return self.trap(span, format!("operator `{}` is not defined for {} and {}", op.symbol(), l.type_name(), r.type_name())),
        })
    }

    // -------------------------------------------------------------- tasks

    /// Run `f` on a new task thread and return the Task value.
    pub fn spawn_task(&self, f: impl FnOnce(&Interp) -> R<Value> + Send + 'static) -> Value {
        let prog = self.prog.clone();
        let rt = self.rt.clone();
        let deadline = self.deadline.get();
        let handle = std::thread::Builder::new().stack_size(TASK_STACK).spawn(move || -> TaskResult {
            let it = Interp::new(prog, rt);
            it.deadline.set(deadline);
            match f(&it) {
                Ok(v) => Ok(v),
                Err(Unwind::Return(v)) => Ok(v),
                Err(Unwind::Trap(t)) => Err(it.render_trap(&t)),
                Err(Unwind::Exit(code)) => {
                    crate::rtext::shutdown(&it);
                    std::process::exit(code)
                }
            }
        });
        match handle {
            Ok(h) => Value::Task(Arc::new(TaskCell { state: Mutex::new(Some(TaskState::Running(h))) })),
            Err(e) => Value::Task(Arc::new(TaskCell { state: Mutex::new(Some(TaskState::Done(Err(format!("could not start a task: {}", e))))) })),
        }
    }

    fn spawn(&self, inner: &CExpr, fr: &mut Vec<Value>, span: Span) -> R<Value> {
        Ok(match inner {
            CExpr::Call(fid, args, _, cspan) => {
                let vals = self.eval_args(args, fr)?;
                let (fid, cspan) = (*fid, *cspan);
                self.spawn_task(move |it| Ok(it.call(fid, vals, &[], cspan)?.0))
            }
            CExpr::CallMethod(iid, mi, args, _, cspan) => {
                let vals = self.eval_args(args, fr)?;
                let cspan = *cspan;
                let fid = match vals.first() {
                    Some(recv) => self.method_target(*iid, *mi, recv, cspan)?,
                    None => return self.trap(cspan, "interface call without a receiver"),
                };
                self.spawn_task(move |it| Ok(it.call(fid, vals, &[], cspan)?.0))
            }
            CExpr::CallValue(f, args, cspan) => {
                let fv = self.eval(f, fr)?;
                let vals = self.eval_args(args, fr)?;
                let cspan = *cspan;
                self.spawn_task(move |it| it.call_value(&fv, vals, cspan))
            }
            CExpr::CallGoal(gid, args, cspan) => {
                let vals = self.eval_args(args, fr)?;
                let (gid, cspan) = (*gid as usize, *cspan);
                self.spawn_task(move |it| crate::goal::call_goal(it, gid, vals, cspan))
            }
            CExpr::CallBuiltin(b, args, cspan) => {
                let vals = self.eval_args(args, fr)?;
                let (b, cspan) = (*b, *cspan);
                self.spawn_task(move |it| {
                    let mut vals = vals;
                    it.call_builtin(b, &mut vals, cspan)
                })
            }
            other => {
                // Not a plain call: evaluate now and wrap the finished result.
                let _ = span;
                let v = self.eval(other, fr)?;
                Value::Task(Arc::new(TaskCell { state: Mutex::new(Some(TaskState::Done(Ok(v)))) }))
            }
        })
    }

    fn await_one(&self, cell: &TaskCell, span: Span) -> R<Value> {
        let mut guard = cell.state.lock().unwrap();
        let result = match guard.take() {
            Some(TaskState::Running(h)) => match h.join() {
                Ok(r) => r,
                Err(_) => Err("the task crashed".to_string()),
            },
            Some(TaskState::Done(r)) => r,
            None => Err("the task result was already taken".to_string()),
        };
        *guard = Some(TaskState::Done(result.clone()));
        match result {
            Ok(v) => Ok(v),
            Err(msg) => self.trap(span, format!("awaited task failed:\n{}", msg)),
        }
    }

    pub fn await_value(&self, v: &Value, span: Span) -> R<Value> {
        match v {
            Value::Task(cell) => self.await_one(cell, span),
            Value::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items.iter() {
                    out.push(self.await_value(item, span)?);
                }
                Ok(Value::list(out))
            }
            other => Ok(other.clone()),
        }
    }

    // ------------------------------------------------------------ driver

    /// Evaluate an expression in a fresh frame of `nslots` slots pre-filled with `init`.
    pub fn eval_in_frame(&self, e: &CExpr, frame: &mut Vec<Value>) -> R<Value> {
        self.eval(e, frame)
    }
}

pub fn compare_vals(op: CmpOp, l: &Value, r: &Value) -> bool {
    match op {
        CmpOp::Eq | CmpOp::Is => l == r,
        CmpOp::Ne | CmpOp::IsNot => l != r,
        CmpOp::Lt => compare(l, r) == Some(Ordering::Less),
        CmpOp::Le => matches!(compare(l, r), Some(Ordering::Less | Ordering::Equal)),
        CmpOp::Gt => compare(l, r) == Some(Ordering::Greater),
        CmpOp::Ge => matches!(compare(l, r), Some(Ordering::Greater | Ordering::Equal)),
        CmpOp::In => contains(r, l),
        CmpOp::NotIn => !contains(r, l),
    }
}

pub fn contains(container: &Value, item: &Value) -> bool {
    match container {
        Value::List(items) | Value::Tuple(items) => items.iter().any(|x| x == item),
        Value::Set(d) | Value::Dict(d) => d.contains(item),
        Value::Str(s) => match item {
            Value::Str(sub) => s.contains(&**sub),
            _ => false,
        },
        _ => false,
    }
}

/// How a program run ended.
pub enum Outcome {
    Ok,
    /// An `Err` propagated out of the top level with `?`.
    Error(String),
    Trap(String),
    Exit(i32),
}

/// Run module initialisers and then `main()` (if the entry file has no top-level code).
pub fn run_program(it: &Interp) -> Outcome {
    let finish = |r: R<(Value, Vec<Value>)>| -> Option<Outcome> {
        match r {
            Ok((Value::Err(e), _)) => {
                let msg = match &*e {
                    Value::Obj(o) => o.fields.first().map(|m| it.show(m)).unwrap_or_default(),
                    other => it.show(other),
                };
                Some(Outcome::Error(msg))
            }
            Ok(_) => None,
            Err(Unwind::Trap(t)) => Some(Outcome::Trap(it.render_trap(&t))),
            Err(Unwind::Exit(code)) => Some(Outcome::Exit(code)),
            Err(Unwind::Return(_)) => None,
        }
    };
    for init in &it.prog.inits {
        if let Some(o) = finish(it.call(*init, Vec::new(), &[], Span::default())) {
            return o;
        }
    }
    if !it.prog.entry_has_code {
        if let Some(main) = it.prog.main_fn {
            if let Some(o) = finish(it.call(main, Vec::new(), &[], Span::default())) {
                return o;
            }
        }
    }
    Outcome::Ok
}
