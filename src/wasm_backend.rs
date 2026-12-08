//! Ahead-of-time backend: Core IR -> WebAssembly, written out directly as a binary module.
//!
//! No external tool is involved. This file holds both halves:
//!
//! * a small WebAssembly **emitter** (`Module`, `Code`): sections, LEB128, function bodies;
//! * the **compiler** that lowers Core IR functions onto it.
//!
//! What is compiled today is the numeric core of the language: `int` (i64), `float` (f64) and
//! `bool` (i32) values, locals, arithmetic and comparisons, `if` / `while` /
//! `for ... in range(...)`, `return`, `assert`, and direct calls between such functions
//! (recursion included). A function that needs anything else is *left out* and reported with
//! the reason — nothing is approximated. To make that airtight, `compile` runs every function
//! through the same generator twice: once to learn whether it (and everything it calls) is
//! supported, and once more to emit it with the final function indices. There is no separate
//! "is this supported?" predicate that could disagree with the code generator.
//!
//! Semantics are those of the interpreter (`interp.rs`), including the traps: integer overflow,
//! division by zero, a failed `assert`... A trap stores a code and the source line in the
//! exported globals `iris_trap` / `iris_trap_line` and then executes `unreachable`, so the host
//! sees an ordinary WebAssembly trap and can ask why (`trap_message`). The one deliberate
//! difference: recursion depth is bounded by the engine's stack, not by the interpreter's
//! fixed number of calls.
//!
//! Module interface: every function asked for in `exports` that could be compiled is exported
//! under its own name; `int` is an `i64` (a `BigInt` in JavaScript), `float` an `f64`, `bool`
//! an `i32` holding 0 or 1. The module has no imports and no memory.
//!
//! `tests/wasm_backend.rs` compares compiled code with the interpreter call by call. What is covered,
//! and how strings and heap values come next, is in docs/ARCHITECTURE.md ("Straight to
//! WebAssembly").

use crate::ast::{BinOp, CmpOp};
use crate::diag::Span;
use crate::ir::*;
use crate::types::Type;
use crate::value::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

// ================================================================= emitter

/// Append an unsigned LEB128 integer.
pub fn uleb(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Append a signed LEB128 integer.
pub fn sleb(out: &mut Vec<u8>, mut v: i64) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        let negative = byte & 0x40 != 0;
        if (v == 0 && !negative) || (v == -1 && negative) {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn put_name(out: &mut Vec<u8>, s: &str) {
    uleb(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn put_section(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    out.push(id);
    uleb(out, body.len() as u64);
    out.extend_from_slice(body);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValType {
    I32,
    I64,
    F64,
}

impl ValType {
    pub fn byte(self) -> u8 {
        match self {
            ValType::I32 => 0x7F,
            ValType::I64 => 0x7E,
            ValType::F64 => 0x7C,
        }
    }
}

/// The opcodes the backend emits (WebAssembly 1.0 numbering).
pub mod op {
    pub const UNREACHABLE: u8 = 0x00;
    pub const BLOCK: u8 = 0x02;
    pub const LOOP: u8 = 0x03;
    pub const IF: u8 = 0x04;
    pub const ELSE: u8 = 0x05;
    pub const END: u8 = 0x0B;
    pub const BR: u8 = 0x0C;
    pub const BR_IF: u8 = 0x0D;
    pub const RETURN: u8 = 0x0F;
    pub const CALL: u8 = 0x10;
    pub const DROP: u8 = 0x1A;
    pub const SELECT: u8 = 0x1B;
    pub const LOCAL_GET: u8 = 0x20;
    pub const LOCAL_SET: u8 = 0x21;
    pub const LOCAL_TEE: u8 = 0x22;
    pub const GLOBAL_SET: u8 = 0x24;
    pub const I32_CONST: u8 = 0x41;
    pub const I64_CONST: u8 = 0x42;
    pub const F64_CONST: u8 = 0x44;
    pub const I32_EQZ: u8 = 0x45;
    pub const I32_EQ: u8 = 0x46;
    pub const I32_NE: u8 = 0x47;
    pub const I64_EQZ: u8 = 0x50;
    pub const I64_EQ: u8 = 0x51;
    pub const I64_NE: u8 = 0x52;
    pub const I64_LT_S: u8 = 0x53;
    pub const I64_LT_U: u8 = 0x54;
    pub const I64_GT_S: u8 = 0x55;
    pub const I64_GT_U: u8 = 0x56;
    pub const I64_LE_S: u8 = 0x57;
    pub const I64_GE_S: u8 = 0x59;
    pub const F64_EQ: u8 = 0x61;
    pub const F64_NE: u8 = 0x62;
    pub const F64_LT: u8 = 0x63;
    pub const F64_GT: u8 = 0x64;
    pub const F64_LE: u8 = 0x65;
    pub const F64_GE: u8 = 0x66;
    pub const I32_AND: u8 = 0x71;
    pub const I32_OR: u8 = 0x72;
    pub const I32_XOR: u8 = 0x73;
    pub const I64_ADD: u8 = 0x7C;
    pub const I64_SUB: u8 = 0x7D;
    pub const I64_MUL: u8 = 0x7E;
    pub const I64_DIV_S: u8 = 0x7F;
    pub const I64_REM_S: u8 = 0x81;
    pub const I64_REM_U: u8 = 0x82;
    pub const I64_AND: u8 = 0x83;
    pub const I64_OR: u8 = 0x84;
    pub const I64_XOR: u8 = 0x85;
    pub const I64_SHL: u8 = 0x86;
    pub const I64_SHR_S: u8 = 0x87;
    pub const I64_SHR_U: u8 = 0x88;
    pub const F64_ABS: u8 = 0x99;
    pub const F64_NEG: u8 = 0x9A;
    pub const F64_CEIL: u8 = 0x9B;
    pub const F64_FLOOR: u8 = 0x9C;
    pub const F64_TRUNC: u8 = 0x9D;
    pub const F64_NEAREST: u8 = 0x9E;
    pub const F64_SQRT: u8 = 0x9F;
    pub const F64_ADD: u8 = 0xA0;
    pub const F64_SUB: u8 = 0xA1;
    pub const F64_MUL: u8 = 0xA2;
    pub const F64_DIV: u8 = 0xA3;
    pub const I64_EXTEND_I32_U: u8 = 0xAD;
    pub const I64_TRUNC_F64_S: u8 = 0xB0;
    pub const F64_CONVERT_I64_S: u8 = 0xB9;
}

/// The instructions of one function body, encoded as they are appended.
#[derive(Default)]
pub struct Code {
    bytes: Vec<u8>,
}

impl Code {
    pub fn new() -> Code {
        Code::default()
    }

    /// An instruction without immediates.
    pub fn op(&mut self, opcode: u8) {
        self.bytes.push(opcode);
    }

    fn op_index(&mut self, opcode: u8, index: u32) {
        self.bytes.push(opcode);
        uleb(&mut self.bytes, index as u64);
    }

    pub fn local_get(&mut self, local: u32) {
        self.op_index(op::LOCAL_GET, local);
    }
    pub fn local_set(&mut self, local: u32) {
        self.op_index(op::LOCAL_SET, local);
    }
    pub fn local_tee(&mut self, local: u32) {
        self.op_index(op::LOCAL_TEE, local);
    }
    pub fn global_set(&mut self, global: u32) {
        self.op_index(op::GLOBAL_SET, global);
    }
    pub fn call(&mut self, func: u32) {
        self.op_index(op::CALL, func);
    }
    /// Branch to the `depth`-th enclosing block (0 = innermost).
    pub fn br(&mut self, depth: u32) {
        self.op_index(op::BR, depth);
    }
    pub fn br_if(&mut self, depth: u32) {
        self.op_index(op::BR_IF, depth);
    }

    pub fn i32_const(&mut self, v: i32) {
        self.bytes.push(op::I32_CONST);
        sleb(&mut self.bytes, v as i64);
    }
    pub fn i64_const(&mut self, v: i64) {
        self.bytes.push(op::I64_CONST);
        sleb(&mut self.bytes, v);
    }
    pub fn f64_const(&mut self, v: f64) {
        self.bytes.push(op::F64_CONST);
        self.bytes.extend_from_slice(&v.to_bits().to_le_bytes());
    }

    fn block_type(result: Option<ValType>) -> u8 {
        result.map(ValType::byte).unwrap_or(0x40)
    }
    pub fn block(&mut self, result: Option<ValType>) {
        self.bytes.push(op::BLOCK);
        self.bytes.push(Code::block_type(result));
    }
    pub fn loop_(&mut self, result: Option<ValType>) {
        self.bytes.push(op::LOOP);
        self.bytes.push(Code::block_type(result));
    }
    /// `if`. Returns where its block type is stored, for `set_block_type` once the type is known.
    pub fn if_(&mut self, result: Option<ValType>) -> usize {
        self.bytes.push(op::IF);
        self.bytes.push(Code::block_type(result));
        self.bytes.len() - 1
    }
    pub fn set_block_type(&mut self, at: usize, result: Option<ValType>) {
        self.bytes[at] = Code::block_type(result);
    }
    pub fn else_(&mut self) {
        self.bytes.push(op::ELSE);
    }
    pub fn end(&mut self) {
        self.bytes.push(op::END);
    }
}

struct FuncEntry {
    name: String,
    ty: u32,
    locals: Vec<ValType>,
    body: Vec<u8>,
}

/// A WebAssembly module under construction. Functions are declared first (which fixes their
/// indices, so bodies can call each other in any order) and defined afterwards.
///
/// Sections are written in the order the format requires; the ones this backend does not need
/// yet (imports, memory, data) slot in at their fixed positions in `finish` when heap values
/// arrive. Imported functions come first in the function index space, so they must be added
/// before the first `declare`.
#[derive(Default)]
pub struct Module {
    types: Vec<(Vec<ValType>, Vec<ValType>)>,
    funcs: Vec<FuncEntry>,
    globals: Vec<(ValType, bool, i32)>,
    exports: Vec<(String, u8, u32)>,
}

impl Module {
    pub fn new() -> Module {
        Module::default()
    }

    fn func_type(&mut self, params: &[ValType], results: &[ValType]) -> u32 {
        if let Some(i) = self.types.iter().position(|(p, r)| p == params && r == results) {
            return i as u32;
        }
        self.types.push((params.to_vec(), results.to_vec()));
        self.types.len() as u32 - 1
    }

    /// Reserve a function index. `name` goes into the name section (stack traces, profilers).
    pub fn declare(&mut self, name: &str, params: &[ValType], results: &[ValType]) -> u32 {
        let ty = self.func_type(params, results);
        self.funcs.push(FuncEntry { name: name.to_string(), ty, locals: Vec::new(), body: Vec::new() });
        self.funcs.len() as u32 - 1
    }

    /// Give a declared function its locals (beyond the parameters) and its body.
    pub fn define(&mut self, func: u32, locals: Vec<ValType>, code: Code) {
        let f = &mut self.funcs[func as usize];
        f.locals = locals;
        f.body = code.bytes;
    }

    pub fn global_i32(&mut self, mutable: bool, init: i32) -> u32 {
        self.globals.push((ValType::I32, mutable, init));
        self.globals.len() as u32 - 1
    }

    pub fn export_func(&mut self, name: &str, func: u32) {
        self.exports.push((name.to_string(), 0x00, func));
    }

    pub fn export_global(&mut self, name: &str, global: u32) {
        self.exports.push((name.to_string(), 0x03, global));
    }

    /// The finished binary.
    pub fn finish(&self) -> Vec<u8> {
        let mut out = b"\0asm".to_vec();
        out.extend_from_slice(&[1, 0, 0, 0]);

        // 1: types
        if !self.types.is_empty() {
            let mut s = Vec::new();
            uleb(&mut s, self.types.len() as u64);
            for (params, results) in &self.types {
                s.push(0x60);
                uleb(&mut s, params.len() as u64);
                s.extend(params.iter().map(|t| t.byte()));
                uleb(&mut s, results.len() as u64);
                s.extend(results.iter().map(|t| t.byte()));
            }
            put_section(&mut out, 1, &s);
        }
        // 3: the type of every function
        if !self.funcs.is_empty() {
            let mut s = Vec::new();
            uleb(&mut s, self.funcs.len() as u64);
            for f in &self.funcs {
                uleb(&mut s, f.ty as u64);
            }
            put_section(&mut out, 3, &s);
        }
        // 6: globals
        if !self.globals.is_empty() {
            let mut s = Vec::new();
            uleb(&mut s, self.globals.len() as u64);
            for (ty, mutable, init) in &self.globals {
                s.push(ty.byte());
                s.push(*mutable as u8);
                s.push(op::I32_CONST);
                sleb(&mut s, *init as i64);
                s.push(op::END);
            }
            put_section(&mut out, 6, &s);
        }
        // 7: exports
        if !self.exports.is_empty() {
            let mut s = Vec::new();
            uleb(&mut s, self.exports.len() as u64);
            for (name, kind, index) in &self.exports {
                put_name(&mut s, name);
                s.push(*kind);
                uleb(&mut s, *index as u64);
            }
            put_section(&mut out, 7, &s);
        }
        // 10: code
        if !self.funcs.is_empty() {
            let mut s = Vec::new();
            uleb(&mut s, self.funcs.len() as u64);
            for f in &self.funcs {
                let mut groups: Vec<(u32, ValType)> = Vec::new();
                for t in &f.locals {
                    match groups.last_mut() {
                        Some((n, ty)) if ty == t => *n += 1,
                        _ => groups.push((1, *t)),
                    }
                }
                let mut body = Vec::new();
                uleb(&mut body, groups.len() as u64);
                for (n, ty) in groups {
                    uleb(&mut body, n as u64);
                    body.push(ty.byte());
                }
                body.extend_from_slice(&f.body);
                body.push(op::END);
                uleb(&mut s, body.len() as u64);
                s.extend_from_slice(&body);
            }
            put_section(&mut out, 10, &s);
        }
        // 0: custom section "name", subsection 1 = function names
        if !self.funcs.is_empty() {
            let mut names = Vec::new();
            uleb(&mut names, self.funcs.len() as u64);
            for (i, f) in self.funcs.iter().enumerate() {
                uleb(&mut names, i as u64);
                put_name(&mut names, &f.name);
            }
            let mut s = Vec::new();
            put_name(&mut s, "name");
            s.push(1);
            uleb(&mut s, names.len() as u64);
            s.extend_from_slice(&names);
            put_section(&mut out, 0, &s);
        }
        out
    }
}

// ================================================================== traps

pub const TRAP_OVERFLOW: u32 = 1;
pub const TRAP_DIV_ZERO: u32 = 2;
pub const TRAP_MOD_ZERO: u32 = 3;
pub const TRAP_NEG_EXPONENT: u32 = 4;
pub const TRAP_SHIFT: u32 = 5;
pub const TRAP_FLOAT_TO_INT: u32 = 6;
pub const TRAP_SQRT: u32 = 7;
pub const TRAP_ASSERT: u32 = 8;
pub const TRAP_RANGE_STEP: u32 = 9;

/// Exported globals a host reads after catching a trap.
pub const TRAP_GLOBAL: &str = "iris_trap";
pub const TRAP_LINE_GLOBAL: &str = "iris_trap_line";

/// What a value of the `iris_trap` global means.
pub fn trap_message(code: u32) -> &'static str {
    match code {
        TRAP_OVERFLOW => "integer overflow",
        TRAP_DIV_ZERO => "division by zero",
        TRAP_MOD_ZERO => "modulo by zero",
        TRAP_NEG_EXPONENT => "negative exponent on an int",
        TRAP_SHIFT => "shift amount out of range",
        TRAP_FLOAT_TO_INT => "float cannot be converted to int",
        TRAP_SQRT => "math.sqrt of a negative number",
        TRAP_ASSERT => "assertion failed",
        TRAP_RANGE_STEP => "range() step must not be zero",
        _ => "no trap recorded",
    }
}

// =============================================================== compiler

/// The value types of the numeric core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ty {
    Int,
    Float,
    Bool,
}

impl Ty {
    fn of(t: &Type) -> Option<Ty> {
        match t {
            Type::Int => Some(Ty::Int),
            Type::Float => Some(Ty::Float),
            Type::Bool => Some(Ty::Bool),
            _ => None,
        }
    }

    fn val(self) -> ValType {
        match self {
            Ty::Int => ValType::I64,
            Ty::Float => ValType::F64,
            Ty::Bool => ValType::I32,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Ty::Int => "int",
            Ty::Float => "float",
            Ty::Bool => "bool",
        }
    }
}

/// Why a function cannot be compiled yet.
#[derive(Clone, Debug)]
struct Unsupported {
    reason: String,
    span: Span,
}

type Res<T> = Result<T, Unsupported>;

/// Which part of the language a type belongs to, for the "not supported" report.
fn missing_feature(t: &Type) -> &'static str {
    match t {
        Type::Str => "strings are not compiled yet",
        Type::List(_) | Type::Set(_) | Type::Dict(..) | Type::Tuple(_) => "collections are not compiled yet",
        Type::Class(..) | Type::Enum(..) => "classes and enums are not compiled yet",
        Type::Option(_) | Type::Result(_) | Type::NoneT => "`None`, `T?` and `Result` values are not compiled yet",
        Type::Fn(..) => "function values are not compiled yet",
        Type::Param(_) | Type::Var(_) => "generic functions are not compiled yet",
        Type::Json => "`Json` values are not compiled yet",
        Type::Task(_) => "tasks are not compiled yet",
        _ => "only `int`, `float` and `bool` are compiled so far",
    }
}

/// How a function is called at the WebAssembly level, if it can be.
struct Sig {
    params: Vec<Ty>,
    ret: Option<Ty>,
}

fn signature(prog: &Program, fid: FnId) -> Result<Sig, String> {
    let f = &prog.fns[fid as usize];
    if f.builtin.is_some() {
        return Err("it is implemented by the runtime, which is not compiled yet".to_string());
    }
    if !f.capture_slots.is_empty() {
        return Err("it is a closure (function values are not compiled yet)".to_string());
    }
    let mut params = Vec::new();
    for p in &f.params {
        if p.is_mut {
            return Err(format!("parameter `{}` is `mut` (writing back to the caller is not compiled yet)", p.name));
        }
        match Ty::of(&p.ty) {
            Some(t) => params.push(t),
            None => return Err(format!("parameter `{}` has type `{}` ({})", p.name, p.ty.show(&prog.meta), missing_feature(&p.ty))),
        }
    }
    let ret = match &f.ret {
        Type::NoneT => None,
        t => match Ty::of(t) {
            Some(t) => Some(t),
            None => return Err(format!("it returns `{}` ({})", t.show(&prog.meta), missing_feature(t))),
        },
    };
    Ok(Sig { params, ret })
}

/// Does evaluating `e` assign a local? Only `Tee` does (the temporaries of chained comparisons).
fn has_tee(e: &CExpr) -> bool {
    match e {
        CExpr::Tee(..) => true,
        CExpr::Const(_) | CExpr::Local(_) | CExpr::Global(_) => false,
        CExpr::Bin(_, a, b, _) | CExpr::Cmp(_, a, b) | CExpr::And(a, b) | CExpr::Or(a, b) => has_tee(a) || has_tee(b),
        CExpr::Neg(a, _) | CExpr::Invert(a) | CExpr::Not(a) | CExpr::Truthy(a) | CExpr::ToFloat(a) => has_tee(a),
        CExpr::IfExp(c, a, b) => has_tee(c) || has_tee(a) || has_tee(b),
        CExpr::Call(_, args, _, _) | CExpr::CallBuiltin(_, args, _) | CExpr::List(args) => args.iter().any(has_tee),
        // Nothing else is compiled; assume the worst.
        _ => true,
    }
}

/// Some source position inside `e`, for the "not supported" report.
fn span_of(e: &CExpr) -> Option<Span> {
    match e {
        CExpr::Bin(_, _, _, s)
        | CExpr::Neg(_, s)
        | CExpr::Call(_, _, _, s)
        | CExpr::CallBuiltin(_, _, s)
        | CExpr::CallBuiltinMut(_, _, _, s)
        | CExpr::CallValue(_, _, s)
        | CExpr::CallGoal(_, _, s)
        | CExpr::Index(_, _, s)
        | CExpr::Slice(_, _, _, _, s)
        | CExpr::Decode(_, _, s)
        | CExpr::Spawn(_, s)
        | CExpr::Await(_, s) => Some(*s),
        CExpr::Tee(_, a) | CExpr::Invert(a) | CExpr::Not(a) | CExpr::Truthy(a) | CExpr::ToFloat(a) | CExpr::MkOk(a) | CExpr::MkErr(a) | CExpr::Try(a, _) | CExpr::Field(a, _) => span_of(a),
        CExpr::Cmp(_, a, b) | CExpr::And(a, b) | CExpr::Or(a, b) | CExpr::OrElse(a, b) | CExpr::Coalesce(a, b) | CExpr::In(a, b, _) => span_of(a).or_else(|| span_of(b)),
        CExpr::IfExp(c, a, b) => span_of(c).or_else(|| span_of(a)).or_else(|| span_of(b)),
        CExpr::List(items) | CExpr::Tuple(items) | CExpr::Set(items) | CExpr::New(_, items) | CExpr::Variant(_, _, items) => items.iter().find_map(span_of),
        _ => None,
    }
}

/// A variable slot of the Core IR function, mapped to WebAssembly locals on first assignment.
#[derive(Clone)]
enum Slot {
    Unset,
    Scalar(Ty, u32),
    /// A tuple of scalars lives in one local per element (the temporaries of `a, b = b, a`).
    Tuple(Vec<(Ty, u32)>),
}

/// An operand that can be read any number of times without evaluating anything again.
#[derive(Clone, Copy)]
enum Atom {
    Local(u32),
    Int(i64),
    Float(f64),
}

/// Function indices; known once every function has been analysed.
#[derive(Default)]
struct Link {
    funcs: HashMap<FnId, u32>,
    trap: u32,
    mul: u32,
    pow: u32,
    gcd: u32,
}

/// Runtime helpers a function calls.
#[derive(Clone, Copy, Default)]
struct RtUse {
    mul: bool,
    pow: bool,
    gcd: bool,
}

struct Generated {
    locals: Vec<ValType>,
    code: Code,
    calls: Vec<(FnId, Span)>,
    rt: RtUse,
}

struct FnGen<'a> {
    prog: &'a Program,
    link: &'a Link,
    code: Code,
    nparams: u32,
    /// Locals beyond the parameters.
    locals: Vec<ValType>,
    /// Temporaries that are free to be reused.
    free: Vec<u32>,
    slots: Vec<Slot>,
    ret: Option<Ty>,
    /// Number of statement-level blocks currently open.
    depth: u32,
    /// Per enclosing loop: the block depth to leave for `break` and for `continue`.
    loops: Vec<(u32, u32)>,
    calls: Vec<(FnId, Span)>,
    rt: RtUse,
    /// Best-known source position of the statement being compiled.
    at: Span,
}

impl<'a> FnGen<'a> {
    fn no<T>(&self, span: Option<Span>, reason: impl Into<String>) -> Res<T> {
        let span = span.filter(|s| *s != Span::default()).unwrap_or(self.at);
        Err(Unsupported { reason: reason.into(), span })
    }

    /// A combination the checker never produces. Refusing it keeps a front-end change from
    /// turning into a silent miscompilation.
    fn unexpected<T>(&self, what: impl AsRef<str>) -> Res<T> {
        self.no(None, format!("unexpected Core IR ({})", what.as_ref()))
    }

    fn line(&self, span: Span) -> u32 {
        if span == Span::default() {
            return 0;
        }
        self.prog.sources.file(span.file).map(|f| f.line_col(span.lo).0 as u32).unwrap_or(0)
    }

    // ------------------------------------------------------------ locals

    fn new_local(&mut self, ty: ValType) -> u32 {
        self.locals.push(ty);
        self.nparams + self.locals.len() as u32 - 1
    }

    fn temp(&mut self, ty: ValType) -> u32 {
        let nparams = self.nparams;
        let locals = &self.locals;
        if let Some(i) = self.free.iter().position(|l| locals[(*l - nparams) as usize] == ty) {
            return self.free.swap_remove(i);
        }
        self.new_local(ty)
    }

    /// A temporary that is handed back when the enclosing operation is done.
    fn scratch(&mut self, ty: ValType, temps: &mut Vec<u32>) -> u32 {
        let t = self.temp(ty);
        temps.push(t);
        t
    }

    fn release(&mut self, temps: Vec<u32>) {
        self.free.extend(temps);
    }

    /// The local of a scalar variable, created on its first assignment.
    fn slot_local(&mut self, slot: u32, ty: Ty) -> Res<u32> {
        match self.slots.get(slot as usize).cloned() {
            Some(Slot::Unset) => {
                let l = self.new_local(ty.val());
                self.slots[slot as usize] = Slot::Scalar(ty, l);
                Ok(l)
            }
            Some(Slot::Scalar(have, l)) if have == ty => Ok(l),
            Some(Slot::Scalar(have, _)) => self.unexpected(format!("a `{}` variable is assigned a `{}`", have.name(), ty.name())),
            Some(Slot::Tuple(_)) => self.unexpected("a tuple variable is assigned a number"),
            None => self.unexpected("a variable slot is out of range"),
        }
    }

    // ------------------------------------------------------------- traps

    /// Record the trap and stop. Whatever follows in the same block is dead code.
    fn trap(&mut self, code: u32, line: u32) {
        self.code.i32_const(code as i32);
        self.code.i32_const(line as i32);
        self.code.call(self.link.trap);
        self.code.op(op::UNREACHABLE);
    }

    /// Trap when the `i32` on top of the stack is non-zero.
    fn trap_if(&mut self, code: u32, line: u32) {
        self.code.if_(None);
        self.trap(code, line);
        self.code.end();
    }

    // ---------------------------------------------------------- operands

    fn get(&mut self, a: Atom) {
        match a {
            Atom::Local(l) => self.code.local_get(l),
            Atom::Int(v) => self.code.i64_const(v),
            Atom::Float(v) => self.code.f64_const(v),
        }
    }

    /// Start evaluating an operand. A numeric constant or a plain variable needs no code and
    /// comes back as an `Atom`; anything else is evaluated onto the stack (`None`).
    /// `pin` evaluates a variable onto the stack as well: it is set when code that runs before
    /// the operand is consumed could assign that variable.
    fn operand(&mut self, e: &CExpr, pin: bool) -> Res<(Option<Atom>, Ty)> {
        match e {
            CExpr::Const(Value::Int(v)) => Ok((Some(Atom::Int(*v)), Ty::Int)),
            CExpr::Const(Value::Float(v)) => Ok((Some(Atom::Float(*v)), Ty::Float)),
            CExpr::Local(s) if !pin => match self.slots.get(*s as usize) {
                Some(Slot::Scalar(ty, l)) => Ok((Some(Atom::Local(*l)), *ty)),
                _ => Ok((None, self.expr(e)?)),
            },
            _ => Ok((None, self.expr(e)?)),
        }
    }

    /// Finish an operand as an atom: a value `operand` left on the stack moves into a temporary.
    fn settle(&mut self, a: Option<Atom>, ty: Ty, temps: &mut Vec<u32>) -> Atom {
        match a {
            Some(a) => a,
            None => {
                let t = self.scratch(ty.val(), temps);
                self.code.local_set(t);
                Atom::Local(t)
            }
        }
    }

    /// Finish an operand on the stack.
    fn push(&mut self, a: Option<Atom>) {
        if let Some(a) = a {
            self.get(a);
        }
    }

    /// Evaluate an expression of a known type onto the stack.
    fn typed(&mut self, e: &CExpr, want: Ty, what: &str) -> Res<()> {
        let got = self.expr(e)?;
        if got != want {
            return self.unexpected(format!("{} is a `{}`, expected `{}`", what, got.name(), want.name()));
        }
        Ok(())
    }

    // ------------------------------------------------------- expressions

    /// Compile `e`; its value ends up on the stack.
    fn expr(&mut self, e: &CExpr) -> Res<Ty> {
        match e {
            CExpr::Const(Value::Int(v)) => {
                self.code.i64_const(*v);
                Ok(Ty::Int)
            }
            CExpr::Const(Value::Float(v)) => {
                self.code.f64_const(*v);
                Ok(Ty::Float)
            }
            CExpr::Const(Value::Bool(b)) => {
                self.code.i32_const(*b as i32);
                Ok(Ty::Bool)
            }
            CExpr::Const(Value::Str(_)) => self.no(None, "uses a string (strings are not compiled yet)"),
            CExpr::Const(Value::None) => self.no(None, "uses `None` (`None`, `T?` and `Result` values are not compiled yet)"),
            CExpr::Const(other) => self.no(None, format!("uses a constant {} (only `int`, `float` and `bool` are compiled so far)", other.type_name())),
            CExpr::Local(s) => match self.slots.get(*s as usize) {
                Some(Slot::Scalar(ty, l)) => {
                    let (ty, l) = (*ty, *l);
                    self.code.local_get(l);
                    Ok(ty)
                }
                Some(Slot::Tuple(_)) => self.no(None, "uses a tuple as a value (collections are not compiled yet)"),
                _ => self.unexpected("a variable is read before it is assigned"),
            },
            CExpr::Global(g) => {
                let name = self.prog.global_names.get(*g as usize).map(String::as_str).unwrap_or("?");
                self.no(None, format!("reads the module-level variable `{}` (module state is not compiled yet)", name))
            }
            CExpr::Tee(s, inner) => {
                let t = self.expr(inner)?;
                let l = self.slot_local(*s, t)?;
                self.code.local_tee(l);
                Ok(t)
            }
            CExpr::Bin(op, a, b, span) => self.bin(*op, a, b, *span),
            CExpr::Neg(a, span) => {
                let line = self.line(*span);
                let (first, t) = self.operand(a, false)?;
                match t {
                    Ty::Int => {
                        let mut temps = Vec::new();
                        let x = self.settle(first, t, &mut temps);
                        self.neg(x, line);
                        self.release(temps);
                    }
                    Ty::Float => {
                        self.push(first);
                        self.code.op(op::F64_NEG);
                    }
                    Ty::Bool => return self.unexpected("unary `-` on a `bool`"),
                }
                Ok(t)
            }
            CExpr::Invert(a) => {
                self.typed(a, Ty::Int, "the operand of `~`")?;
                self.code.i64_const(-1);
                self.code.op(op::I64_XOR);
                Ok(Ty::Int)
            }
            CExpr::Cmp(op, a, b) => self.cmp(*op, a, b),
            CExpr::And(a, b) => {
                self.typed(a, Ty::Bool, "the left side of `and`")?;
                self.code.if_(Some(ValType::I32));
                self.typed(b, Ty::Bool, "the right side of `and`")?;
                self.code.else_();
                self.code.i32_const(0);
                self.code.end();
                Ok(Ty::Bool)
            }
            CExpr::Or(a, b) => {
                self.typed(a, Ty::Bool, "the left side of `or`")?;
                self.code.if_(Some(ValType::I32));
                self.code.i32_const(1);
                self.code.else_();
                self.typed(b, Ty::Bool, "the right side of `or`")?;
                self.code.end();
                Ok(Ty::Bool)
            }
            CExpr::Not(a) => {
                self.typed(a, Ty::Bool, "the operand of `not`")?;
                self.code.op(op::I32_EQZ);
                Ok(Ty::Bool)
            }
            CExpr::Truthy(a) => {
                match self.expr(a)? {
                    Ty::Int => {
                        self.code.i64_const(0);
                        self.code.op(op::I64_NE);
                    }
                    Ty::Float => {
                        self.code.f64_const(0.0);
                        self.code.op(op::F64_NE);
                    }
                    Ty::Bool => {}
                }
                Ok(Ty::Bool)
            }
            CExpr::IfExp(c, a, b) => {
                self.typed(c, Ty::Bool, "the condition")?;
                let at = self.code.if_(None);
                let ta = self.expr(a)?;
                self.code.set_block_type(at, Some(ta.val()));
                self.code.else_();
                let tb = self.expr(b)?;
                if ta != tb {
                    return self.unexpected(format!("the branches of a conditional expression are `{}` and `{}`", ta.name(), tb.name()));
                }
                self.code.end();
                Ok(ta)
            }
            CExpr::ToFloat(a) => {
                match self.expr(a)? {
                    Ty::Int => self.code.op(op::F64_CONVERT_I64_S),
                    Ty::Float => {}
                    Ty::Bool => return self.unexpected("a `bool` is converted to `float`"),
                }
                Ok(Ty::Float)
            }
            CExpr::Call(fid, args, writebacks, span) => match self.call(*fid, args, writebacks, *span)? {
                Some(t) => Ok(t),
                None => self.no(Some(*span), format!("uses the `None` result of `{}` as a value (`None` is not compiled yet)", self.prog.fns[*fid as usize].name)),
            },
            CExpr::CallBuiltin(b, args, span) => self.builtin(*b, args, *span),
            CExpr::Index(obj, idx, span) => match (&**obj, &**idx) {
                (CExpr::Local(s), CExpr::Const(Value::Int(i))) if matches!(self.slots.get(*s as usize), Some(Slot::Tuple(_))) => {
                    let Some(Slot::Tuple(parts)) = self.slots.get(*s as usize).cloned() else { return self.unexpected("a tuple slot changed kind") };
                    let n = parts.len() as i64;
                    let j = if *i < 0 { *i + n } else { *i };
                    if j < 0 || j >= n {
                        return self.unexpected("a tuple index is out of range");
                    }
                    let (ty, l) = parts[j as usize];
                    self.code.local_get(l);
                    Ok(ty)
                }
                _ => self.no(Some(*span), "indexes a value (collections and strings are not compiled yet)"),
            },

            // ---- everything below is outside the numeric core ----
            CExpr::In(..) => self.no(span_of(e), "uses `in` (collections and strings are not compiled yet)"),
            CExpr::OrElse(..) | CExpr::Coalesce(..) => self.no(span_of(e), "uses `or` to pick a value (strings, collections and `T?` are not compiled yet)"),
            CExpr::CallBuiltinMut(b, _, _, span) => self.no(Some(*span), format!("calls the built-in `{}`, which is not compiled yet", builtin_name(*b))),
            CExpr::CallValue(_, _, span) => self.no(Some(*span), "calls a function value (function values are not compiled yet)"),
            CExpr::CallGoal(gid, _, span) => {
                let name = self.prog.goals.get(*gid as usize).map(|g| g.name.as_str()).unwrap_or("?");
                self.no(Some(*span), format!("calls the goal `{}` (goals need the runtime, which is not compiled yet)", name))
            }
            CExpr::Closure(..) => self.no(None, "creates a function value (function values are not compiled yet)"),
            CExpr::New(cid, _) => {
                let name = self.prog.meta.classes.get(*cid as usize).map(|c| c.name.as_str()).unwrap_or("?");
                self.no(span_of(e), format!("creates a `{}` (classes and enums are not compiled yet)", name))
            }
            CExpr::Variant(eid, ..) => {
                let name = self.prog.meta.enums.get(*eid as usize).map(|c| c.name.as_str()).unwrap_or("?");
                self.no(span_of(e), format!("creates a `{}` (classes and enums are not compiled yet)", name))
            }
            CExpr::Field(..) => self.no(span_of(e), "reads a field (classes and enums are not compiled yet)"),
            CExpr::Slice(_, _, _, _, span) => self.no(Some(*span), "slices a value (collections and strings are not compiled yet)"),
            CExpr::List(_) => self.no(span_of(e), "builds a list (collections are not compiled yet)"),
            CExpr::Tuple(_) => self.no(span_of(e), "builds a tuple (collections are not compiled yet)"),
            CExpr::Set(_) => self.no(span_of(e), "builds a set (collections are not compiled yet)"),
            CExpr::Dict(_) => self.no(span_of(e), "builds a dict (collections are not compiled yet)"),
            CExpr::Comp(_) => self.no(span_of(e), "uses a comprehension (collections are not compiled yet)"),
            CExpr::FStr(_) => self.no(span_of(e), "builds a string (strings are not compiled yet)"),
            CExpr::MkOk(_) | CExpr::MkErr(_) | CExpr::Try(..) => self.no(span_of(e), "uses `Result` or `?` (`None`, `T?` and `Result` values are not compiled yet)"),
            CExpr::Decode(_, _, span) => self.no(Some(*span), "parses JSON (strings are not compiled yet)"),
            CExpr::Spawn(_, span) | CExpr::Await(_, span) => self.no(Some(*span), "uses tasks (`spawn` / `await` are not compiled yet)"),
            // Core IR grows with the language; a form this backend has never seen is refused.
            #[allow(unreachable_patterns)]
            _ => self.no(span_of(e), "uses a part of the language that is not compiled yet"),
        }
    }

    fn bin(&mut self, op: BinOp, a: &CExpr, b: &CExpr, span: Span) -> Res<Ty> {
        let line = self.line(span);
        let (first, ta) = self.operand(a, has_tee(b))?;
        let mut temps = Vec::new();
        match ta {
            Ty::Int => {
                let x = self.settle(first, ta, &mut temps);
                let (second, tb) = self.operand(b, false)?;
                if tb != Ty::Int {
                    return self.mixed(op, ta, tb, span);
                }
                let y = self.settle(second, tb, &mut temps);
                self.int_op(op, x, y, line, span, &mut temps)?;
            }
            Ty::Float => self.float_op(op, first, b, line, span, &mut temps)?,
            Ty::Bool => {
                let opcode = match op {
                    BinOp::BitAnd => op::I32_AND,
                    BinOp::BitOr => op::I32_OR,
                    BinOp::BitXor => op::I32_XOR,
                    _ => return self.mixed(op, ta, ta, span),
                };
                self.push(first);
                let tb = self.expr(b)?;
                if tb != Ty::Bool {
                    return self.mixed(op, ta, tb, span);
                }
                self.code.op(opcode);
            }
        }
        self.release(temps);
        Ok(ta)
    }

    fn mixed<T>(&self, op: BinOp, a: Ty, b: Ty, span: Span) -> Res<T> {
        self.no(Some(span), format!("unexpected Core IR (`{}` on `{}` and `{}`)", op.symbol(), a.name(), b.name()))
    }

    /// Integer arithmetic with the interpreter's traps. Leaves the result on the stack.
    fn int_op(&mut self, op: BinOp, x: Atom, y: Atom, line: u32, span: Span, temps: &mut Vec<u32>) -> Res<()> {
        match (op, x, y) {
            // x + c overflows exactly when x is beyond a bound known at compile time.
            (BinOp::Add, x, Atom::Int(c)) | (BinOp::Add, Atom::Int(c), x) => {
                if c > 0 {
                    self.get(x);
                    self.code.i64_const(i64::MAX - c);
                    self.code.op(op::I64_GT_S);
                    self.trap_if(TRAP_OVERFLOW, line);
                } else if c < 0 {
                    self.get(x);
                    self.code.i64_const(i64::MIN - c);
                    self.code.op(op::I64_LT_S);
                    self.trap_if(TRAP_OVERFLOW, line);
                }
                self.get(x);
                if c != 0 {
                    self.code.i64_const(c);
                    self.code.op(op::I64_ADD);
                }
            }
            (BinOp::Add, _, _) => {
                // Overflow: both operands have the sign the result does not have.
                let r = self.scratch(ValType::I64, temps);
                self.get(x);
                self.get(y);
                self.code.op(op::I64_ADD);
                self.code.local_tee(r);
                self.get(x);
                self.code.op(op::I64_XOR);
                self.code.local_get(r);
                self.get(y);
                self.code.op(op::I64_XOR);
                self.code.op(op::I64_AND);
                self.code.i64_const(0);
                self.code.op(op::I64_LT_S);
                self.trap_if(TRAP_OVERFLOW, line);
                self.code.local_get(r);
            }
            (BinOp::Sub, x, Atom::Int(c)) => {
                if c > 0 {
                    self.get(x);
                    self.code.i64_const(i64::MIN + c);
                    self.code.op(op::I64_LT_S);
                    self.trap_if(TRAP_OVERFLOW, line);
                } else if c < 0 {
                    self.get(x);
                    self.code.i64_const(i64::MAX + c);
                    self.code.op(op::I64_GT_S);
                    self.trap_if(TRAP_OVERFLOW, line);
                }
                self.get(x);
                if c != 0 {
                    self.code.i64_const(c);
                    self.code.op(op::I64_SUB);
                }
            }
            (BinOp::Sub, _, _) => {
                // Overflow: the operands differ in sign and the result's sign is not x's.
                let r = self.scratch(ValType::I64, temps);
                self.get(x);
                self.get(y);
                self.code.op(op::I64_SUB);
                self.code.local_set(r);
                self.get(x);
                self.get(y);
                self.code.op(op::I64_XOR);
                self.get(x);
                self.code.local_get(r);
                self.code.op(op::I64_XOR);
                self.code.op(op::I64_AND);
                self.code.i64_const(0);
                self.code.op(op::I64_LT_S);
                self.trap_if(TRAP_OVERFLOW, line);
                self.code.local_get(r);
            }
            (BinOp::Mul, x, Atom::Int(c)) | (BinOp::Mul, Atom::Int(c), x) => self.mul_const(x, c, line),
            (BinOp::Mul, _, _) => self.mul(x, y, line),
            (BinOp::FloorDiv, x, Atom::Int(c)) => match c {
                0 => self.trap(TRAP_DIV_ZERO, line),
                1 => self.get(x),
                -1 => self.neg(x, line),
                _ => {
                    // Truncated quotient, minus one when the division was inexact and the
                    // exact quotient is negative.
                    let q = self.scratch(ValType::I64, temps);
                    self.get(x);
                    self.code.i64_const(c);
                    self.code.op(op::I64_DIV_S);
                    self.code.local_tee(q);
                    self.code.local_get(q);
                    self.code.i64_const(c);
                    self.code.op(op::I64_MUL);
                    self.get(x);
                    self.code.op(op::I64_NE);
                    self.get(x);
                    self.code.i64_const(0);
                    self.code.op(if c > 0 { op::I64_LT_S } else { op::I64_GT_S });
                    self.code.op(op::I32_AND);
                    self.code.op(op::I64_EXTEND_I32_U);
                    self.code.op(op::I64_SUB);
                }
            },
            (BinOp::FloorDiv, _, _) => {
                self.get(y);
                self.code.op(op::I64_EQZ);
                self.trap_if(TRAP_DIV_ZERO, line);
                self.min_by_minus_one(x, y, line);
                let q = self.scratch(ValType::I64, temps);
                self.get(x);
                self.get(y);
                self.code.op(op::I64_DIV_S);
                self.code.local_tee(q);
                self.code.local_get(q);
                self.get(y);
                self.code.op(op::I64_MUL);
                self.get(x);
                self.code.op(op::I64_NE);
                self.get(x);
                self.get(y);
                self.code.op(op::I64_XOR);
                self.code.i64_const(0);
                self.code.op(op::I64_LT_S);
                self.code.op(op::I32_AND);
                self.code.op(op::I64_EXTEND_I32_U);
                self.code.op(op::I64_SUB);
            }
            (BinOp::Mod, x, Atom::Int(c)) => match c {
                0 => self.trap(TRAP_MOD_ZERO, line),
                1 => self.code.i64_const(0),
                -1 => {
                    // The interpreter's `checked_rem` refuses MIN % -1.
                    self.get(x);
                    self.code.i64_const(i64::MIN);
                    self.code.op(op::I64_EQ);
                    self.trap_if(TRAP_OVERFLOW, line);
                    self.code.i64_const(0);
                }
                _ => {
                    // The remainder takes the sign of the divisor.
                    let r = self.scratch(ValType::I64, temps);
                    self.get(x);
                    self.code.i64_const(c);
                    self.code.op(op::I64_REM_S);
                    self.code.local_set(r);
                    self.code.local_get(r);
                    self.code.i64_const(c);
                    self.code.op(op::I64_ADD);
                    self.code.local_get(r);
                    self.code.local_get(r);
                    self.code.i64_const(0);
                    self.code.op(if c > 0 { op::I64_LT_S } else { op::I64_GT_S });
                    self.code.op(op::SELECT);
                }
            },
            (BinOp::Mod, _, _) => {
                self.get(y);
                self.code.op(op::I64_EQZ);
                self.trap_if(TRAP_MOD_ZERO, line);
                self.min_by_minus_one(x, y, line);
                let r = self.scratch(ValType::I64, temps);
                self.get(x);
                self.get(y);
                self.code.op(op::I64_REM_S);
                self.code.local_set(r);
                self.code.local_get(r);
                self.get(y);
                self.code.op(op::I64_ADD);
                self.code.local_get(r);
                self.code.local_get(r);
                self.code.i64_const(0);
                self.code.op(op::I64_NE);
                self.code.local_get(r);
                self.get(y);
                self.code.op(op::I64_XOR);
                self.code.i64_const(0);
                self.code.op(op::I64_LT_S);
                self.code.op(op::I32_AND);
                self.code.op(op::SELECT);
            }
            (BinOp::Pow, x, Atom::Int(c)) if c <= 2 => match c {
                2 => self.mul(x, x, line),
                1 => self.get(x),
                0 => self.code.i64_const(1),
                _ => self.trap(TRAP_NEG_EXPONENT, line),
            },
            (BinOp::Pow, _, _) => {
                self.get(x);
                self.get(y);
                self.code.i32_const(line as i32);
                self.code.call(self.link.pow);
                self.rt.pow = true;
                self.rt.mul = true;
            }
            // `x << n` is `x * 2**n` with the overflow check of a multiplication.
            (BinOp::Shl, x, Atom::Int(c)) => {
                if (0..64).contains(&c) {
                    self.mul_const(x, 1i64 << c, line);
                } else {
                    self.trap(TRAP_SHIFT, line);
                }
            }
            (BinOp::Shl, _, _) => {
                self.get(y);
                self.code.i64_const(63);
                self.code.op(op::I64_GT_U);
                self.trap_if(TRAP_SHIFT, line);
                let m = self.scratch(ValType::I64, temps);
                self.code.i64_const(1);
                self.get(y);
                self.code.op(op::I64_SHL);
                self.code.local_set(m);
                self.mul(x, Atom::Local(m), line);
            }
            // `x >> n` keeps the sign; shifting by 64 or more gives 0 or -1.
            (BinOp::Shr, x, Atom::Int(c)) => {
                if c < 0 {
                    self.trap(TRAP_SHIFT, line);
                } else {
                    self.get(x);
                    self.code.i64_const(c.min(63));
                    self.code.op(op::I64_SHR_S);
                }
            }
            (BinOp::Shr, _, _) => {
                self.get(y);
                self.code.i64_const(0);
                self.code.op(op::I64_LT_S);
                self.trap_if(TRAP_SHIFT, line);
                self.get(x);
                self.get(y);
                self.code.i64_const(63);
                self.get(y);
                self.code.i64_const(63);
                self.code.op(op::I64_LT_U);
                self.code.op(op::SELECT);
                self.code.op(op::I64_SHR_S);
            }
            (BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor, _, _) => {
                self.get(x);
                self.get(y);
                self.code.op(match op {
                    BinOp::BitAnd => op::I64_AND,
                    BinOp::BitOr => op::I64_OR,
                    _ => op::I64_XOR,
                });
            }
            // The checker turns `int / int` into a float division.
            (BinOp::Div, _, _) => return self.mixed(op, Ty::Int, Ty::Int, span),
        }
        Ok(())
    }

    /// `MIN // -1` and `MIN % -1` do not fit: the interpreter reports an overflow.
    fn min_by_minus_one(&mut self, x: Atom, y: Atom, line: u32) {
        self.get(x);
        self.code.i64_const(i64::MIN);
        self.code.op(op::I64_EQ);
        self.get(y);
        self.code.i64_const(-1);
        self.code.op(op::I64_EQ);
        self.code.op(op::I32_AND);
        self.trap_if(TRAP_OVERFLOW, line);
    }

    /// `-x`, trapping on the one value that has no negation.
    fn neg(&mut self, x: Atom, line: u32) {
        self.get(x);
        self.code.i64_const(i64::MIN);
        self.code.op(op::I64_EQ);
        self.trap_if(TRAP_OVERFLOW, line);
        self.code.i64_const(0);
        self.get(x);
        self.code.op(op::I64_SUB);
    }

    /// `x * c`: the product fits exactly when `x` lies in a range known at compile time.
    fn mul_const(&mut self, x: Atom, c: i64, line: u32) {
        match c {
            0 => self.code.i64_const(0),
            1 => self.get(x),
            -1 => self.neg(x, line),
            _ => {
                let (lo, hi) = if c > 0 { (i64::MIN / c, i64::MAX / c) } else { (i64::MAX / c, i64::MIN / c) };
                self.get(x);
                self.code.i64_const(lo);
                self.code.op(op::I64_SUB);
                self.code.i64_const(hi.wrapping_sub(lo));
                self.code.op(op::I64_GT_U);
                self.trap_if(TRAP_OVERFLOW, line);
                self.get(x);
                self.code.i64_const(c);
                self.code.op(op::I64_MUL);
            }
        }
    }

    /// `x * y`. Two values that fit in 32 bits cannot overflow; every other pair goes through
    /// the exact check in the runtime helper.
    fn mul(&mut self, x: Atom, y: Atom, line: u32) {
        self.get(x);
        self.code.i64_const(1 << 31);
        self.code.op(op::I64_ADD);
        self.get(y);
        self.code.i64_const(1 << 31);
        self.code.op(op::I64_ADD);
        self.code.op(op::I64_OR);
        self.code.i64_const(1 << 32);
        self.code.op(op::I64_LT_U);
        self.code.if_(Some(ValType::I64));
        self.get(x);
        self.get(y);
        self.code.op(op::I64_MUL);
        self.code.else_();
        self.get(x);
        self.get(y);
        self.code.i32_const(line as i32);
        self.code.call(self.link.mul);
        self.code.end();
        self.rt.mul = true;
    }

    /// Float arithmetic; `first` is the left operand as `operand` returned it.
    fn float_op(&mut self, op: BinOp, first: Option<Atom>, b: &CExpr, line: u32, span: Span, temps: &mut Vec<u32>) -> Res<()> {
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul => {
                self.push(first);
                let tb = self.expr(b)?;
                if tb != Ty::Float {
                    return self.mixed(op, Ty::Float, tb, span);
                }
                self.code.op(match op {
                    BinOp::Add => op::F64_ADD,
                    BinOp::Sub => op::F64_SUB,
                    _ => op::F64_MUL,
                });
            }
            BinOp::Div | BinOp::FloorDiv => {
                self.push(first);
                let (second, tb) = self.operand(b, false)?;
                if tb != Ty::Float {
                    return self.mixed(op, Ty::Float, tb, span);
                }
                match second {
                    Some(Atom::Float(c)) if c == 0.0 => {
                        self.trap(TRAP_DIV_ZERO, line);
                        return Ok(());
                    }
                    Some(Atom::Float(c)) => self.code.f64_const(c),
                    Some(y) => {
                        self.get(y);
                        self.code.f64_const(0.0);
                        self.code.op(op::F64_EQ);
                        self.trap_if(TRAP_DIV_ZERO, line);
                        self.get(y);
                    }
                    None => {
                        let t = self.scratch(ValType::F64, temps);
                        self.code.local_tee(t);
                        self.code.f64_const(0.0);
                        self.code.op(op::F64_EQ);
                        self.trap_if(TRAP_DIV_ZERO, line);
                        self.code.local_get(t);
                    }
                }
                self.code.op(op::F64_DIV);
                if op == BinOp::FloorDiv {
                    self.code.op(op::F64_FLOOR);
                }
            }
            BinOp::Mod => {
                // The interpreter's formula: a - b * floor(a / b).
                let x = self.settle(first, Ty::Float, temps);
                let (second, tb) = self.operand(b, false)?;
                if tb != Ty::Float {
                    return self.mixed(op, Ty::Float, tb, span);
                }
                let y = self.settle(second, Ty::Float, temps);
                match y {
                    Atom::Float(c) if c == 0.0 => {
                        self.trap(TRAP_MOD_ZERO, line);
                        return Ok(());
                    }
                    Atom::Float(_) => {}
                    _ => {
                        self.get(y);
                        self.code.f64_const(0.0);
                        self.code.op(op::F64_EQ);
                        self.trap_if(TRAP_MOD_ZERO, line);
                    }
                }
                self.get(x);
                self.get(y);
                self.get(x);
                self.get(y);
                self.code.op(op::F64_DIV);
                self.code.op(op::F64_FLOOR);
                self.code.op(op::F64_MUL);
                self.code.op(op::F64_SUB);
            }
            BinOp::Pow => return self.no(Some(span), "raises a float to a power (`**` on floats needs a math library, which is not compiled yet)"),
            _ => return self.mixed(op, Ty::Float, Ty::Float, span),
        }
        Ok(())
    }

    fn cmp(&mut self, op: CmpOp, a: &CExpr, b: &CExpr) -> Res<Ty> {
        // `is` compares by value in Iris; the checker already rewrites it.
        let op = match op {
            CmpOp::Is => CmpOp::Eq,
            CmpOp::IsNot => CmpOp::Ne,
            CmpOp::In | CmpOp::NotIn => return self.no(span_of(b).or_else(|| span_of(a)), "uses `in` (collections and strings are not compiled yet)"),
            other => other,
        };
        let (first, ta) = self.operand(a, has_tee(b))?;
        let is_eq = matches!(op, CmpOp::Eq | CmpOp::Ne);
        // Iris treats NaN as equal to NaN (values are comparable and hashable). When one side
        // is a constant that is not NaN, plain IEEE equality gives the same answer.
        let plain = |e: Option<Atom>| matches!(e, Some(Atom::Float(c)) if !c.is_nan());
        let b_plain = matches!(b, CExpr::Const(Value::Float(c)) if !c.is_nan());
        if ta == Ty::Float && is_eq && !plain(first) && !b_plain {
            let mut temps = Vec::new();
            let x = self.settle(first, Ty::Float, &mut temps);
            let (second, tb) = self.operand(b, false)?;
            if tb != Ty::Float {
                return self.unexpected(format!("`{}` between `float` and `{}`", op.symbol(), tb.name()));
            }
            let y = self.settle(second, Ty::Float, &mut temps);
            self.get(x);
            self.get(y);
            self.code.op(op::F64_EQ);
            self.get(x);
            self.get(x);
            self.code.op(op::F64_NE);
            self.get(y);
            self.get(y);
            self.code.op(op::F64_NE);
            self.code.op(op::I32_AND);
            self.code.op(op::I32_OR);
            if op == CmpOp::Ne {
                self.code.op(op::I32_EQZ);
            }
            self.release(temps);
            return Ok(Ty::Bool);
        }
        self.push(first);
        let tb = self.expr(b)?;
        if ta != tb {
            return self.unexpected(format!("`{}` between `{}` and `{}`", op.symbol(), ta.name(), tb.name()));
        }
        let opcode = match (ta, op) {
            (Ty::Int, CmpOp::Eq) => op::I64_EQ,
            (Ty::Int, CmpOp::Ne) => op::I64_NE,
            (Ty::Int, CmpOp::Lt) => op::I64_LT_S,
            (Ty::Int, CmpOp::Le) => op::I64_LE_S,
            (Ty::Int, CmpOp::Gt) => op::I64_GT_S,
            (Ty::Int, CmpOp::Ge) => op::I64_GE_S,
            (Ty::Float, CmpOp::Eq) => op::F64_EQ,
            (Ty::Float, CmpOp::Ne) => op::F64_NE,
            (Ty::Float, CmpOp::Lt) => op::F64_LT,
            (Ty::Float, CmpOp::Le) => op::F64_LE,
            (Ty::Float, CmpOp::Gt) => op::F64_GT,
            (Ty::Float, CmpOp::Ge) => op::F64_GE,
            (Ty::Bool, CmpOp::Eq) => op::I32_EQ,
            (Ty::Bool, CmpOp::Ne) => op::I32_NE,
            _ => return self.unexpected(format!("`{}` between two `{}` values", op.symbol(), ta.name())),
        };
        self.code.op(opcode);
        Ok(Ty::Bool)
    }

    /// A direct call. `None` when the callee returns nothing.
    fn call(&mut self, fid: FnId, args: &[CExpr], writebacks: &[(u32, Place)], span: Span) -> Res<Option<Ty>> {
        let prog = self.prog;
        let callee = &prog.fns[fid as usize];
        if !writebacks.is_empty() {
            return self.no(Some(span), format!("passes a `mut` argument to `{}` (writing back to the caller is not compiled yet)", callee.name));
        }
        let sig = match signature(prog, fid) {
            Ok(s) => s,
            Err(why) => return self.no(Some(span), format!("calls `{}`, which is not compiled: {}", callee.name, why)),
        };
        if args.len() != sig.params.len() {
            return self.unexpected(format!("`{}` takes {} argument(s), got {}", callee.name, sig.params.len(), args.len()));
        }
        for (a, want) in args.iter().zip(sig.params.iter()) {
            self.typed(a, *want, "an argument")?;
        }
        self.calls.push((fid, span));
        self.code.call(self.link.funcs.get(&fid).copied().unwrap_or(0));
        Ok(sig.ret)
    }

    /// The float on the stack becomes an int; values an `int` cannot hold trap, as in the interpreter.
    fn float_to_int(&mut self, line: u32) {
        let t = self.temp(ValType::F64);
        self.code.local_tee(t);
        self.code.op(op::F64_ABS);
        self.code.f64_const(9.2e18);
        self.code.op(op::F64_LT);
        self.code.op(op::I32_EQZ);
        self.trap_if(TRAP_FLOAT_TO_INT, line);
        self.code.local_get(t);
        self.code.op(op::I64_TRUNC_F64_S);
        self.free.push(t);
    }

    /// The built-in functions that map onto exact machine operations.
    fn builtin(&mut self, b: B, args: &[CExpr], span: Span) -> Res<Ty> {
        let line = self.line(span);
        match (b, args) {
            (B::Abs, [x]) => {
                let (first, t) = self.operand(x, false)?;
                match t {
                    Ty::Int => {
                        let mut temps = Vec::new();
                        let x = self.settle(first, t, &mut temps);
                        self.get(x);
                        self.code.i64_const(i64::MIN);
                        self.code.op(op::I64_EQ);
                        self.trap_if(TRAP_OVERFLOW, line);
                        self.code.i64_const(0);
                        self.get(x);
                        self.code.op(op::I64_SUB);
                        self.get(x);
                        self.get(x);
                        self.code.i64_const(0);
                        self.code.op(op::I64_LT_S);
                        self.code.op(op::SELECT);
                        self.release(temps);
                    }
                    Ty::Float => {
                        self.push(first);
                        self.code.op(op::F64_ABS);
                    }
                    Ty::Bool => return self.unexpected("`abs` of a `bool`"),
                }
                Ok(t)
            }
            (B::FloatToInt, [x]) => {
                self.typed(x, Ty::Float, "the argument of `int`")?;
                self.float_to_int(line);
                Ok(Ty::Int)
            }
            (B::Round | B::MathFloor | B::MathCeil | B::MathTrunc, [x]) => {
                self.typed(x, Ty::Float, "the argument")?;
                self.code.op(match b {
                    B::Round => op::F64_NEAREST,
                    B::MathFloor => op::F64_FLOOR,
                    B::MathCeil => op::F64_CEIL,
                    _ => op::F64_TRUNC,
                });
                self.float_to_int(line);
                Ok(Ty::Int)
            }
            (B::BoolToInt, [x]) => {
                self.typed(x, Ty::Bool, "the argument of `int`")?;
                self.code.op(op::I64_EXTEND_I32_U);
                Ok(Ty::Int)
            }
            (B::MathSqrt, [x]) => {
                self.typed(x, Ty::Float, "the argument of `math.sqrt`")?;
                let t = self.temp(ValType::F64);
                self.code.local_tee(t);
                self.code.f64_const(0.0);
                self.code.op(op::F64_LT);
                self.trap_if(TRAP_SQRT, line);
                self.code.local_get(t);
                self.code.op(op::F64_SQRT);
                self.free.push(t);
                Ok(Ty::Float)
            }
            (B::MathFabs, [x]) => {
                self.typed(x, Ty::Float, "the argument of `math.fabs`")?;
                self.code.op(op::F64_ABS);
                Ok(Ty::Float)
            }
            (B::MathIsnan, [x]) => {
                self.typed(x, Ty::Float, "the argument of `math.isnan`")?;
                let t = self.temp(ValType::F64);
                self.code.local_tee(t);
                self.code.local_get(t);
                self.code.op(op::F64_NE);
                self.free.push(t);
                Ok(Ty::Bool)
            }
            (B::MathIsinf, [x]) => {
                self.typed(x, Ty::Float, "the argument of `math.isinf`")?;
                self.code.op(op::F64_ABS);
                self.code.f64_const(f64::INFINITY);
                self.code.op(op::F64_EQ);
                Ok(Ty::Bool)
            }
            (B::MathGcd, [x, y]) => {
                self.typed(x, Ty::Int, "an argument of `math.gcd`")?;
                self.typed(y, Ty::Int, "an argument of `math.gcd`")?;
                self.code.call(self.link.gcd);
                self.rt.gcd = true;
                Ok(Ty::Int)
            }
            // `min(a, b, ...)` / `max(a, b, ...)`: the checker wraps the arguments in a list
            // literal. Keep the first of equal values, as the interpreter does.
            (B::MinOf | B::MaxOf, [CExpr::List(items)]) if !items.is_empty() => {
                let t = self.expr(&items[0])?;
                let better = match (t, b) {
                    (Ty::Int, B::MinOf) => op::I64_LT_S,
                    (Ty::Int, _) => op::I64_GT_S,
                    (Ty::Float, B::MinOf) => op::F64_LT,
                    (Ty::Float, _) => op::F64_GT,
                    (Ty::Bool, _) => return self.no(Some(span), format!("takes the `{}` of `bool` values, which is not compiled yet", builtin_name(b))),
                };
                let best = self.temp(t.val());
                self.code.local_set(best);
                for item in &items[1..] {
                    self.typed(item, t, "an argument")?;
                    let x = self.temp(t.val());
                    self.code.local_tee(x);
                    self.code.local_get(best);
                    self.code.local_get(x);
                    self.code.local_get(best);
                    self.code.op(better);
                    self.code.op(op::SELECT);
                    self.code.local_set(best);
                    self.free.push(x);
                }
                self.code.local_get(best);
                self.free.push(best);
                Ok(t)
            }
            _ => self.no(Some(span), format!("calls the built-in `{}`, which is not compiled yet", builtin_name(b))),
        }
    }

    // -------------------------------------------------------- statements

    fn block(&mut self, stmts: &[CStmt]) -> Res<()> {
        for s in stmts {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn here(&mut self, span: Option<Span>) {
        if let Some(s) = span.filter(|s| *s != Span::default()) {
            self.at = s;
        }
    }

    fn stmt(&mut self, s: &CStmt) -> Res<()> {
        match s {
            CStmt::Expr(e) => {
                self.here(span_of(e));
                let has_value = match e {
                    CExpr::Call(fid, args, writebacks, span) => self.call(*fid, args, writebacks, *span)?.is_some(),
                    _ => {
                        self.expr(e)?;
                        true
                    }
                };
                if has_value {
                    self.code.op(op::DROP);
                }
            }
            CStmt::Store(Root::Local(slot), CExpr::Tuple(items)) => {
                self.here(items.iter().find_map(span_of));
                // Every element is evaluated before any is stored: `a, b = b, a`.
                let mut tys = Vec::new();
                for item in items {
                    tys.push(self.expr(item)?);
                }
                let parts: Vec<(Ty, u32)> = match self.slots.get(*slot as usize).cloned() {
                    Some(Slot::Unset) => {
                        let parts: Vec<(Ty, u32)> = tys.iter().map(|t| (*t, self.new_local(t.val()))).collect();
                        self.slots[*slot as usize] = Slot::Tuple(parts.clone());
                        parts
                    }
                    Some(Slot::Tuple(parts)) if parts.iter().map(|(t, _)| *t).eq(tys.iter().copied()) => parts,
                    _ => return self.unexpected("a tuple is assigned to a variable of another type"),
                };
                for (_, l) in parts.iter().rev() {
                    self.code.local_set(*l);
                }
            }
            CStmt::Store(Root::Local(slot), e) => {
                self.here(span_of(e));
                let t = self.expr(e)?;
                let l = self.slot_local(*slot, t)?;
                self.code.local_set(l);
            }
            CStmt::Store(Root::Global(g), e) => {
                self.here(span_of(e));
                let name = self.prog.global_names.get(*g as usize).map(String::as_str).unwrap_or("?");
                return self.no(None, format!("assigns the module-level variable `{}` (module state is not compiled yet)", name));
            }
            CStmt::If(c, then, els) => {
                self.here(span_of(c));
                self.typed(c, Ty::Bool, "the condition")?;
                self.code.if_(None);
                self.depth += 1;
                self.block(then)?;
                if !els.is_empty() {
                    self.code.else_();
                    self.block(els)?;
                }
                self.code.end();
                self.depth -= 1;
            }
            CStmt::While(c, body) => {
                self.here(span_of(c));
                self.code.block(None);
                self.depth += 1;
                let exit = self.depth;
                self.code.loop_(None);
                self.depth += 1;
                let top = self.depth;
                self.typed(c, Ty::Bool, "the condition")?;
                self.code.op(op::I32_EQZ);
                self.code.br_if(self.depth - exit);
                self.loops.push((exit, top));
                self.block(body)?;
                self.loops.pop();
                self.code.br(self.depth - top);
                self.code.end();
                self.code.end();
                self.depth -= 2;
            }
            CStmt::ForRange { var, start, stop, step, body, span } => self.for_range(*var, start, stop, step, body, *span)?,
            CStmt::Return(value) => {
                self.here(value.as_ref().and_then(span_of));
                match (value, self.ret) {
                    (None, None) => {}
                    (Some(CExpr::Const(Value::None)), None) => {}
                    // `return f()` where neither function returns a value.
                    (Some(CExpr::Call(fid, args, writebacks, span)), None) => {
                        if self.call(*fid, args, writebacks, *span)?.is_some() {
                            return self.unexpected("a value is returned from a function that returns `None`");
                        }
                    }
                    (Some(_), None) => return self.unexpected("a value is returned from a function that returns `None`"),
                    (Some(e), Some(want)) => self.typed(e, want, "the returned value")?,
                    (None, Some(_)) => return self.unexpected("`return` without a value"),
                }
                self.code.op(op::RETURN);
            }
            CStmt::Break | CStmt::Continue => {
                let Some((exit, next)) = self.loops.last().copied() else { return self.unexpected("`break` or `continue` outside a loop") };
                let target = if matches!(s, CStmt::Break) { exit } else { next };
                self.code.br(self.depth - target);
            }
            CStmt::Assert(c, msg, span, _) => {
                self.here(Some(*span));
                // The message only matters for the report; a constant one costs nothing.
                if !matches!(msg, None | Some(CExpr::Const(Value::Str(_)))) {
                    return self.no(Some(*span), "builds an `assert` message (strings are not compiled yet)");
                }
                let line = self.line(*span);
                self.typed(c, Ty::Bool, "the asserted condition")?;
                self.code.op(op::I32_EQZ);
                self.trap_if(TRAP_ASSERT, line);
            }
            CStmt::StorePlace(_, _, span) => return self.no(Some(*span), "assigns to a field or an element (classes and collections are not compiled yet)"),
            CStmt::Unpack(_, _, span) => return self.no(Some(*span), "unpacks a value (collections are not compiled yet)"),
            CStmt::ForEach { span, .. } | CStmt::ForEachMut { span, .. } => return self.no(Some(*span), "loops over a collection (only `for ... in range(...)` is compiled so far)"),
            CStmt::Match(_, _, span) => return self.no(Some(*span), "uses `match`, which is not compiled yet"),
            CStmt::Del(_, _, span) => return self.no(Some(*span), "uses `del` (collections are not compiled yet)"),
            #[allow(unreachable_patterns)]
            _ => return self.no(None, "uses a statement that is not compiled yet"),
        }
        Ok(())
    }

    /// A `range` bound, evaluated once: a constant, or a copy in a temporary (the body may
    /// assign the variable the bound was read from).
    fn range_bound(&mut self, e: &CExpr, temps: &mut Vec<u32>) -> Res<Atom> {
        if let CExpr::Const(Value::Int(c)) = e {
            return Ok(Atom::Int(*c));
        }
        self.typed(e, Ty::Int, "a range bound")?;
        let t = self.scratch(ValType::I64, temps);
        self.code.local_set(t);
        Ok(Atom::Local(t))
    }

    /// `for var in range(start, stop, step)`, with the interpreter's exact behaviour: the three
    /// bounds are evaluated once, the loop runs on a hidden counter (assigning the loop variable
    /// in the body does not disturb it), and it ends quietly if the counter would overflow.
    fn for_range(&mut self, var: Root, start: &CExpr, stop: &CExpr, step: &CExpr, body: &[CStmt], span: Span) -> Res<()> {
        self.here(Some(span));
        let Root::Local(var) = var else { return self.no(Some(span), "loops with a module-level variable (module state is not compiled yet)") };
        let line = self.line(span);
        let mut temps = Vec::new();
        let i = self.scratch(ValType::I64, &mut temps);
        self.typed(start, Ty::Int, "a range bound")?;
        self.code.local_set(i);
        let stop = self.range_bound(stop, &mut temps)?;
        let step = self.range_bound(step, &mut temps)?;
        match step {
            Atom::Int(0) => self.trap(TRAP_RANGE_STEP, line),
            Atom::Int(_) => {}
            _ => {
                self.get(step);
                self.code.op(op::I64_EQZ);
                self.trap_if(TRAP_RANGE_STEP, line);
            }
        }
        let var = self.slot_local(var, Ty::Int)?;

        self.code.block(None);
        self.depth += 1;
        let exit = self.depth;
        self.code.loop_(None);
        self.depth += 1;
        let top = self.depth;

        // Leave when the counter has reached `stop` (in the direction of `step`).
        self.code.local_get(i);
        self.get(stop);
        match step {
            Atom::Int(c) => self.code.op(if c >= 0 { op::I64_GE_S } else { op::I64_LE_S }),
            _ => {
                self.code.op(op::I64_GE_S);
                self.code.local_get(i);
                self.get(stop);
                self.code.op(op::I64_LE_S);
                self.get(step);
                self.code.i64_const(0);
                self.code.op(op::I64_GT_S);
                self.code.op(op::SELECT);
            }
        }
        self.code.br_if(self.depth - exit);
        self.code.local_get(i);
        self.code.local_set(var);

        // `continue` leaves this block and lands on the increment.
        self.code.block(None);
        self.depth += 1;
        self.loops.push((exit, self.depth));
        self.block(body)?;
        self.loops.pop();
        self.code.end();
        self.depth -= 1;

        match step {
            // One step towards `stop` cannot leave the range of an int.
            Atom::Int(c) if c == 1 || c == -1 => {}
            Atom::Int(c) => {
                self.code.local_get(i);
                if c > 0 {
                    self.code.i64_const(i64::MAX - c);
                    self.code.op(op::I64_GT_S);
                } else {
                    self.code.i64_const(i64::MIN - c);
                    self.code.op(op::I64_LT_S);
                }
                self.code.br_if(self.depth - exit);
            }
            _ => {
                // Same test as a checked addition; the sum is computed again below.
                self.code.local_get(i);
                self.get(step);
                self.code.op(op::I64_ADD);
                self.code.local_get(i);
                self.code.op(op::I64_XOR);
                self.code.local_get(i);
                self.get(step);
                self.code.op(op::I64_ADD);
                self.get(step);
                self.code.op(op::I64_XOR);
                self.code.op(op::I64_AND);
                self.code.i64_const(0);
                self.code.op(op::I64_LT_S);
                self.code.br_if(self.depth - exit);
            }
        }
        self.code.local_get(i);
        self.get(step);
        self.code.op(op::I64_ADD);
        self.code.local_set(i);
        self.code.br(self.depth - top);
        self.code.end();
        self.code.end();
        self.depth -= 2;
        self.release(temps);
        Ok(())
    }
}

/// Run one function through the code generator. With an empty `link` this is the analysis
/// pass (the code is thrown away); with the real one it is the final code.
fn generate(prog: &Program, fid: FnId, link: &Link, exported: bool) -> Res<Generated> {
    let f = &prog.fns[fid as usize];
    let sig = signature(prog, fid).map_err(|reason| Unsupported { reason, span: f.span })?;
    let nparams = sig.params.len() as u32;
    let mut slots = vec![Slot::Unset; f.nslots.max(nparams) as usize];
    for (i, t) in sig.params.iter().enumerate() {
        slots[i] = Slot::Scalar(*t, i as u32);
    }
    let mut g = FnGen { prog, link, code: Code::new(), nparams, locals: Vec::new(), free: Vec::new(), slots, ret: sig.ret, depth: 0, loops: Vec::new(), calls: Vec::new(), rt: RtUse::default(), at: f.span };
    if exported {
        // A host may pass any i32 where a bool is expected; inside the module a bool is 0 or 1.
        for (i, t) in sig.params.iter().enumerate() {
            if *t == Ty::Bool {
                g.code.local_get(i as u32);
                g.code.i32_const(0);
                g.code.op(op::I32_NE);
                g.code.local_set(i as u32);
            }
        }
    }
    g.block(&f.body)?;
    if sig.ret.is_some() {
        // The checker proved that every path returns; this satisfies the validator.
        g.code.op(op::UNREACHABLE);
    }
    Ok(Generated { locals: g.locals, code: g.code, calls: g.calls, rt: g.rt })
}

// ---------------------------------------------------------------- runtime

/// `iris.trap(code, line)`: record why and where, then stop.
fn rt_trap(code_global: u32, line_global: u32) -> Code {
    let mut c = Code::new();
    c.local_get(0);
    c.global_set(code_global);
    c.local_get(1);
    c.global_set(line_global);
    c.op(op::UNREACHABLE);
    c
}

fn rt_trap_call(c: &mut Code, link: &Link, code: u32, line_local: u32) {
    c.if_(None);
    c.i32_const(code as i32);
    c.local_get(line_local);
    c.call(link.trap);
    c.op(op::UNREACHABLE);
    c.end();
}

/// `iris.mul(a, b, line) -> a * b`, exact: the wrapped product divided by `a` gives `b` back
/// only if nothing was lost. Locals: 0 = a, 1 = b, 2 = line, 3 = product.
fn rt_mul(link: &Link) -> Code {
    let mut c = Code::new();
    c.local_get(0);
    c.op(op::I64_EQZ);
    c.if_(None);
    c.i64_const(0);
    c.op(op::RETURN);
    c.end();
    // a == -1: the division below would itself overflow for MIN.
    c.local_get(0);
    c.i64_const(-1);
    c.op(op::I64_EQ);
    c.if_(None);
    c.local_get(1);
    c.i64_const(i64::MIN);
    c.op(op::I64_EQ);
    rt_trap_call(&mut c, link, TRAP_OVERFLOW, 2);
    c.i64_const(0);
    c.local_get(1);
    c.op(op::I64_SUB);
    c.op(op::RETURN);
    c.end();
    c.local_get(0);
    c.local_get(1);
    c.op(op::I64_MUL);
    c.local_tee(3);
    c.local_get(0);
    c.op(op::I64_DIV_S);
    c.local_get(1);
    c.op(op::I64_NE);
    rt_trap_call(&mut c, link, TRAP_OVERFLOW, 2);
    c.local_get(3);
    c
}

/// `iris.pow(base, exp, line) -> base ** exp` by repeated squaring, with the interpreter's
/// rules: a negative exponent traps, so does one beyond 32 bits, and so does a result that
/// does not fit. Locals: 0 = base, 1 = exp, 2 = line, 3 = accumulator.
fn rt_pow(link: &Link) -> Code {
    let mut c = Code::new();
    c.local_get(1);
    c.i64_const(0);
    c.op(op::I64_LT_S);
    rt_trap_call(&mut c, link, TRAP_NEG_EXPONENT, 2);
    c.local_get(1);
    c.i64_const(u32::MAX as i64);
    c.op(op::I64_GT_S);
    rt_trap_call(&mut c, link, TRAP_OVERFLOW, 2);
    c.local_get(1);
    c.op(op::I64_EQZ);
    c.if_(None);
    c.i64_const(1);
    c.op(op::RETURN);
    c.end();
    c.i64_const(1);
    c.local_set(3);
    c.loop_(None);
    c.local_get(1);
    c.i64_const(1);
    c.op(op::I64_AND);
    c.i64_const(0);
    c.op(op::I64_NE);
    c.if_(None);
    c.local_get(3);
    c.local_get(0);
    c.local_get(2);
    c.call(link.mul);
    c.local_set(3);
    // The last set bit: done. Squaring the base once more could overflow needlessly.
    c.local_get(1);
    c.i64_const(1);
    c.op(op::I64_EQ);
    c.if_(None);
    c.local_get(3);
    c.op(op::RETURN);
    c.end();
    c.end();
    c.local_get(1);
    c.i64_const(1);
    c.op(op::I64_SHR_U);
    c.local_set(1);
    c.local_get(0);
    c.local_get(0);
    c.local_get(2);
    c.call(link.mul);
    c.local_set(0);
    c.br(0);
    c.end();
    c.op(op::UNREACHABLE);
    c
}

/// `iris.gcd(a, b)`: Euclid on the magnitudes, as `math.gcd`. Locals: 0 = a, 1 = b, 2 = scratch.
fn rt_gcd() -> Code {
    let mut c = Code::new();
    for local in [0, 1] {
        c.local_get(local);
        c.i64_const(0);
        c.op(op::I64_LT_S);
        c.if_(None);
        c.i64_const(0);
        c.local_get(local);
        c.op(op::I64_SUB);
        c.local_set(local);
        c.end();
    }
    c.block(None);
    c.loop_(None);
    c.local_get(1);
    c.op(op::I64_EQZ);
    c.br_if(1);
    c.local_get(0);
    c.local_get(1);
    c.op(op::I64_REM_U);
    c.local_set(2);
    c.local_get(1);
    c.local_set(0);
    c.local_get(2);
    c.local_set(1);
    c.br(0);
    c.end();
    c.end();
    c.local_get(0);
    c
}

// ----------------------------------------------------------------- driver

/// A function that made it into the module.
#[derive(Clone, Debug)]
pub struct Compiled {
    pub fid: FnId,
    pub name: String,
    /// `def name(a: int, b: float) -> int`
    pub signature: String,
    /// Exported under its name; otherwise it is only called from inside the module.
    pub exported: bool,
    /// Its index in the module's function index space.
    pub index: u32,
}

/// A function that was asked for but is not in the module, and why.
#[derive(Clone, Debug)]
pub struct Skipped {
    pub fid: FnId,
    pub name: String,
    /// Where the construct that is not supported yet is.
    pub span: Span,
    pub reason: String,
}

pub struct Output {
    /// The module. It is valid even when nothing could be compiled (it then exports no function).
    pub wasm: Vec<u8>,
    pub functions: Vec<Compiled>,
    pub skipped: Vec<Skipped>,
}

fn describe(prog: &Program, fid: FnId) -> String {
    let f = &prog.fns[fid as usize];
    let params: Vec<String> = f.params.iter().map(|p| format!("{}: {}", p.name, p.ty.show(&prog.meta))).collect();
    let ret = if f.ret == Type::NoneT { String::new() } else { format!(" -> {}", f.ret.show(&prog.meta)) };
    format!("def {}({}){}", f.name, params.join(", "), ret)
}

/// Compile `exports` (and everything they call) to one WebAssembly module.
///
/// Each function in `exports` ends up either in `Output::functions`, exported under its name,
/// or in `Output::skipped` with the reason it is not supported yet. A function is skipped as a
/// whole: the backend never emits code for a construct it does not implement exactly.
pub fn compile(prog: &Program, exports: &[FnId]) -> Output {
    // 1. Analyse the exports and, transitively, their callees.
    let analysis = Link::default();
    let mut state: BTreeMap<FnId, Res<Generated>> = BTreeMap::new();
    let mut work: Vec<FnId> = exports.to_vec();
    while let Some(fid) = work.pop() {
        if state.contains_key(&fid) {
            continue;
        }
        let f = &prog.fns[fid as usize];
        let mut r = generate(prog, fid, &analysis, false);
        if exports.contains(&fid) && (f.name == TRAP_GLOBAL || f.name == TRAP_LINE_GLOBAL) {
            r = Err(Unsupported { reason: format!("the export name `{}` is reserved for the module's trap report", f.name), span: f.span });
        }
        if let Ok(g) = &r {
            work.extend(g.calls.iter().map(|(callee, _)| *callee));
        }
        state.insert(fid, r);
    }
    // 2. A function that calls an unsupported one is unsupported too; repeat until stable
    //    (mutual recursion between supported functions stays supported).
    loop {
        let mut broken: Vec<(FnId, Unsupported)> = Vec::new();
        for (fid, r) in &state {
            let Ok(g) = r else { continue };
            for (callee, span) in &g.calls {
                if let Some(Err(why)) = state.get(callee) {
                    let reason = format!("calls `{}`, which is not compiled: {}", prog.fns[*callee as usize].name, why.reason);
                    broken.push((*fid, Unsupported { reason, span: *span }));
                    break;
                }
            }
        }
        if broken.is_empty() {
            break;
        }
        for (fid, why) in broken {
            state.insert(fid, Err(why));
        }
    }
    // 3. What goes into the module: the supported exports and what they reach.
    let mut emit: BTreeSet<FnId> = BTreeSet::new();
    let mut stack: Vec<FnId> = exports.iter().copied().filter(|f| matches!(state.get(f), Some(Ok(_)))).collect();
    while let Some(fid) = stack.pop() {
        if !emit.insert(fid) {
            continue;
        }
        if let Some(Ok(g)) = state.get(&fid) {
            stack.extend(g.calls.iter().map(|(callee, _)| *callee));
        }
    }
    let mut rt = RtUse::default();
    for fid in &emit {
        if let Some(Ok(g)) = state.get(fid) {
            rt.mul |= g.rt.mul;
            rt.pow |= g.rt.pow;
            rt.gcd |= g.rt.gcd;
        }
    }
    // 4. Lay out the module: runtime helpers first, then the functions in source order.
    let mut module = Module::new();
    let code_global = module.global_i32(true, 0);
    let line_global = module.global_i32(true, 0);
    module.export_global(TRAP_GLOBAL, code_global);
    module.export_global(TRAP_LINE_GLOBAL, line_global);
    let mut link = Link { trap: module.declare("iris.trap", &[ValType::I32, ValType::I32], &[]), ..Link::default() };
    if rt.mul {
        link.mul = module.declare("iris.mul", &[ValType::I64, ValType::I64, ValType::I32], &[ValType::I64]);
    }
    if rt.pow {
        link.pow = module.declare("iris.pow", &[ValType::I64, ValType::I64, ValType::I32], &[ValType::I64]);
    }
    if rt.gcd {
        link.gcd = module.declare("iris.gcd", &[ValType::I64, ValType::I64], &[ValType::I64]);
    }
    for fid in &emit {
        let Ok(sig) = signature(prog, *fid) else { continue };
        let params: Vec<ValType> = sig.params.iter().map(|t| t.val()).collect();
        let results: Vec<ValType> = sig.ret.iter().map(|t| t.val()).collect();
        let index = module.declare(&prog.fns[*fid as usize].name, &params, &results);
        link.funcs.insert(*fid, index);
    }
    module.define(link.trap, Vec::new(), rt_trap(code_global, line_global));
    if rt.mul {
        module.define(link.mul, vec![ValType::I64], rt_mul(&link));
    }
    if rt.pow {
        module.define(link.pow, vec![ValType::I64], rt_pow(&link));
    }
    if rt.gcd {
        module.define(link.gcd, vec![ValType::I64], rt_gcd());
    }
    // 5. Generate the final code. The analysis pass accepted exactly this input.
    let mut functions = Vec::new();
    for fid in &emit {
        let exported = exports.contains(fid);
        let index = link.funcs[fid];
        let g = match generate(prog, *fid, &link, exported) {
            Ok(g) => g,
            Err(why) => unreachable!("the AOT backend accepted `{}` and then refused it: {}", prog.fns[*fid as usize].name, why.reason),
        };
        module.define(index, g.locals, g.code);
        let name = prog.fns[*fid as usize].name.clone();
        if exported {
            module.export_func(&name, index);
        }
        functions.push(Compiled { fid: *fid, name, signature: describe(prog, *fid), exported, index });
    }
    let mut skipped = Vec::new();
    let mut seen = BTreeSet::new();
    for fid in exports {
        if !seen.insert(*fid) {
            continue;
        }
        if let Some(Err(why)) = state.get(fid) {
            skipped.push(Skipped { fid: *fid, name: prog.fns[*fid as usize].name.clone(), span: why.span, reason: why.reason.clone() });
        }
    }
    Output { wasm: module.finish(), functions, skipped }
}
