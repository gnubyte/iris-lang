//! A small WebAssembly decoder, validator and interpreter for the test suite.
//!
//! It shares no code with the emitter in `src/wasm_backend.rs`: a module the backend produced
//! is decoded from its bytes, type-checked with the validation algorithm of the WebAssembly
//! specification, and executed here. That lets `cargo test` compare ahead-of-time compiled code
//! with the Iris interpreter on every run, with no browser and no external tool.
//!
//! Only what the backend emits is implemented (i32 / i64 / f64, structured control flow,
//! direct calls, globals). An opcode this file does not know is a decoding error, so the
//! tests fail loudly — rather than silently skip a check — when the backend starts using
//! something new.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VT {
    I32,
    I64,
    F64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Val {
    I32(i32),
    I64(i64),
    F64(f64),
}

impl Val {
    fn ty(self) -> VT {
        match self {
            Val::I32(_) => VT::I32,
            Val::I64(_) => VT::I64,
            Val::F64(_) => VT::F64,
        }
    }
    fn zero(t: VT) -> Val {
        match t {
            VT::I32 => Val::I32(0),
            VT::I64 => Val::I64(0),
            VT::F64 => Val::F64(0.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Trap {
    Unreachable,
    DivideByZero,
    IntegerOverflow,
    InvalidConversion,
    CallStackExhausted,
    /// The test's own budget of instructions ran out (a loop that does not end).
    StepLimit,
}

#[derive(Clone, Copy, Debug)]
enum Instr {
    Unreachable,
    /// Result type, index of the matching `End`.
    Block(Option<VT>, usize),
    Loop(Option<VT>),
    /// Result type, index of the `Else` (or of the `End` when there is none), index of the `End`.
    If(Option<VT>, usize, usize),
    /// Index of the matching `End`.
    Else(usize),
    End,
    Br(u32),
    BrIf(u32),
    Return,
    Call(u32),
    Drop,
    Select,
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    I32Const(i32),
    I64Const(i64),
    F64Const(f64),
    /// A numeric instruction without immediates.
    Num(u8),
}

struct Func {
    ty: usize,
    locals: Vec<VT>,
    code: Vec<Instr>,
}

pub struct Module {
    types: Vec<(Vec<VT>, Vec<VT>)>,
    funcs: Vec<Func>,
    globals: Vec<(VT, bool, Val)>,
    /// name -> (kind: 0 function / 3 global, index)
    exports: HashMap<String, (u8, u32)>,
    pub function_names: HashMap<u32, String>,
}

// ---------------------------------------------------------------- decoding

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8, String> {
        let b = *self.bytes.get(self.pos).ok_or("unexpected end of the module")?;
        self.pos += 1;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).filter(|e| *e <= self.bytes.len()).ok_or("a length runs past the end of the module")?;
        let s = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    /// Unsigned LEB128 of at most `bits` bits, as the specification bounds it.
    fn uleb(&mut self, bits: u32) -> Result<u64, String> {
        let mut result: u64 = 0;
        let mut shift = 0;
        loop {
            let b = self.byte()?;
            if shift >= bits {
                return Err("an unsigned LEB128 integer is too long".into());
            }
            let payload = (b & 0x7F) as u64;
            if shift + 7 > bits && (payload >> (bits - shift)) != 0 {
                return Err("an unsigned LEB128 integer does not fit its type".into());
            }
            result |= payload << shift;
            shift += 7;
            if b & 0x80 == 0 {
                return Ok(result);
            }
        }
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(self.uleb(32)? as u32)
    }

    /// Signed LEB128 of at most `bits` bits.
    fn sleb(&mut self, bits: u32) -> Result<i64, String> {
        let mut result: i64 = 0;
        let mut shift = 0;
        loop {
            let b = self.byte()?;
            if shift >= bits {
                return Err("a signed LEB128 integer is too long".into());
            }
            result |= ((b & 0x7F) as i64) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                if shift < 64 && b & 0x40 != 0 {
                    result |= -1i64 << shift;
                }
                let fits = if bits == 64 { true } else { result >= -(1i64 << (bits - 1)) && result < (1i64 << (bits - 1)) };
                if !fits {
                    return Err("a signed LEB128 integer does not fit its type".into());
                }
                return Ok(result);
            }
        }
    }

    fn name(&mut self) -> Result<String, String> {
        let n = self.u32()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| "a name is not UTF-8".to_string())
    }

    fn valtype(&mut self) -> Result<VT, String> {
        match self.byte()? {
            0x7F => Ok(VT::I32),
            0x7E => Ok(VT::I64),
            0x7C => Ok(VT::F64),
            other => Err(format!("unsupported value type 0x{:02X}", other)),
        }
    }

    fn blocktype(&mut self) -> Result<Option<VT>, String> {
        if self.bytes.get(self.pos) == Some(&0x40) {
            self.pos += 1;
            return Ok(None);
        }
        Ok(Some(self.valtype()?))
    }
}

/// Operand and result types of a numeric instruction.
fn num_sig(op: u8) -> Option<(&'static [VT], VT)> {
    use VT::*;
    Some(match op {
        0x45 => (&[I32], I32),
        0x46..=0x4F => (&[I32, I32], I32),
        0x50 => (&[I64], I32),
        0x51..=0x5A => (&[I64, I64], I32),
        0x61..=0x66 => (&[F64, F64], I32),
        0x67..=0x69 => (&[I32], I32),
        0x6A..=0x78 => (&[I32, I32], I32),
        0x79..=0x7B => (&[I64], I64),
        0x7C..=0x8A => (&[I64, I64], I64),
        0x99..=0x9F => (&[F64], F64),
        0xA0..=0xA6 => (&[F64, F64], F64),
        0xA7 => (&[I64], I32),
        0xAA | 0xAB => (&[F64], I32),
        0xAC | 0xAD => (&[I32], I64),
        0xB0 | 0xB1 => (&[F64], I64),
        0xB7 | 0xB8 => (&[I32], F64),
        0xB9 | 0xBA => (&[I64], F64),
        0xBD => (&[F64], I64),
        0xBF => (&[I64], F64),
        _ => return None,
    })
}

fn decode_body(r: &mut Reader, end: usize) -> Result<Vec<Instr>, String> {
    let mut code: Vec<Instr> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    loop {
        let at = code.len();
        let ins = match r.byte()? {
            0x00 => Instr::Unreachable,
            0x02 => {
                open.push(at);
                Instr::Block(r.blocktype()?, 0)
            }
            0x03 => {
                open.push(at);
                Instr::Loop(r.blocktype()?)
            }
            0x04 => {
                open.push(at);
                Instr::If(r.blocktype()?, 0, 0)
            }
            0x05 => {
                let start = *open.last().ok_or("`else` outside an `if`")?;
                match &mut code[start] {
                    Instr::If(_, els, _) if *els == 0 => *els = at,
                    _ => return Err("`else` does not belong to an `if`".into()),
                }
                Instr::Else(0)
            }
            0x0B => {
                match open.pop() {
                    Some(start) => {
                        let mut else_at = None;
                        match &mut code[start] {
                            Instr::Block(_, e) => *e = at,
                            Instr::If(_, els, e) => {
                                if *els == 0 {
                                    *els = at;
                                } else {
                                    else_at = Some(*els);
                                }
                                *e = at;
                            }
                            _ => {}
                        }
                        if let Some(i) = else_at {
                            code[i] = Instr::Else(at);
                        }
                    }
                    None => {
                        code.push(Instr::End);
                        break;
                    }
                }
                Instr::End
            }
            0x0C => Instr::Br(r.u32()?),
            0x0D => Instr::BrIf(r.u32()?),
            0x0F => Instr::Return,
            0x10 => Instr::Call(r.u32()?),
            0x1A => Instr::Drop,
            0x1B => Instr::Select,
            0x20 => Instr::LocalGet(r.u32()?),
            0x21 => Instr::LocalSet(r.u32()?),
            0x22 => Instr::LocalTee(r.u32()?),
            0x23 => Instr::GlobalGet(r.u32()?),
            0x24 => Instr::GlobalSet(r.u32()?),
            0x41 => Instr::I32Const(r.sleb(32)? as i32),
            0x42 => Instr::I64Const(r.sleb(64)?),
            0x44 => {
                let b: [u8; 8] = r.take(8)?.try_into().unwrap();
                Instr::F64Const(f64::from_bits(u64::from_le_bytes(b)))
            }
            op if num_sig(op).is_some() => Instr::Num(op),
            op => return Err(format!("opcode 0x{:02X} is not implemented by the test VM", op)),
        };
        code.push(ins);
    }
    if r.pos != end {
        return Err("a function body continues after its final `end`".into());
    }
    Ok(code)
}

impl Module {
    /// Decode and validate a binary module.
    pub fn load(bytes: &[u8]) -> Result<Module, String> {
        let mut r = Reader { bytes, pos: 0 };
        if r.take(4)? != b"\0asm" {
            return Err("missing the `\\0asm` magic number".into());
        }
        if r.take(4)? != [1, 0, 0, 0] {
            return Err("unsupported binary version".into());
        }
        let mut m = Module { types: Vec::new(), funcs: Vec::new(), globals: Vec::new(), exports: HashMap::new(), function_names: HashMap::new() };
        let mut func_types: Vec<u32> = Vec::new();
        let mut last_id = 0;
        let mut bodies = 0usize;
        while r.pos < bytes.len() {
            let id = r.byte()?;
            let size = r.u32()? as usize;
            let end = r.pos.checked_add(size).filter(|e| *e <= bytes.len()).ok_or("a section runs past the end of the module")?;
            if id != 0 {
                if id <= last_id {
                    return Err(format!("section {} is out of order", id));
                }
                last_id = id;
            }
            match id {
                0 => {
                    let name = r.name()?;
                    if name == "name" {
                        while r.pos < end {
                            let sub = r.byte()?;
                            let sub_size = r.u32()? as usize;
                            let sub_end = r.pos + sub_size;
                            if sub == 1 {
                                for _ in 0..r.u32()? {
                                    let index = r.u32()?;
                                    let fname = r.name()?;
                                    m.function_names.insert(index, fname);
                                }
                                if r.pos != sub_end {
                                    return Err("the function-name subsection has the wrong size".into());
                                }
                            }
                            r.pos = sub_end;
                        }
                    }
                    r.pos = end;
                }
                1 => {
                    for _ in 0..r.u32()? {
                        if r.byte()? != 0x60 {
                            return Err("a type is not a function type".into());
                        }
                        let mut params = Vec::new();
                        for _ in 0..r.u32()? {
                            params.push(r.valtype()?);
                        }
                        let mut results = Vec::new();
                        for _ in 0..r.u32()? {
                            results.push(r.valtype()?);
                        }
                        if results.len() > 1 {
                            return Err("multiple results are not implemented by the test VM".into());
                        }
                        m.types.push((params, results));
                    }
                }
                3 => {
                    for _ in 0..r.u32()? {
                        func_types.push(r.u32()?);
                    }
                }
                6 => {
                    for _ in 0..r.u32()? {
                        let ty = r.valtype()?;
                        let mutable = match r.byte()? {
                            0 => false,
                            1 => true,
                            _ => return Err("bad global mutability".into()),
                        };
                        let init = match (r.byte()?, ty) {
                            (0x41, VT::I32) => Val::I32(r.sleb(32)? as i32),
                            (0x42, VT::I64) => Val::I64(r.sleb(64)?),
                            _ => return Err("unsupported global initialiser".into()),
                        };
                        if r.byte()? != 0x0B {
                            return Err("a global initialiser does not end with `end`".into());
                        }
                        m.globals.push((ty, mutable, init));
                    }
                }
                7 => {
                    for _ in 0..r.u32()? {
                        let name = r.name()?;
                        let kind = r.byte()?;
                        let index = r.u32()?;
                        if !matches!(kind, 0 | 3) {
                            return Err(format!("export `{}` has an unsupported kind", name));
                        }
                        if m.exports.insert(name.clone(), (kind, index)).is_some() {
                            return Err(format!("duplicate export name `{}`", name));
                        }
                    }
                }
                10 => {
                    let n = r.u32()? as usize;
                    if n != func_types.len() {
                        return Err("the code section and the function section disagree".into());
                    }
                    for ty in &func_types {
                        let body_size = r.u32()? as usize;
                        let body_end = r.pos.checked_add(body_size).filter(|e| *e <= end).ok_or("a function body runs past its section")?;
                        let mut locals = Vec::new();
                        for _ in 0..r.u32()? {
                            let count = r.u32()?;
                            let t = r.valtype()?;
                            locals.extend(std::iter::repeat(t).take(count as usize));
                        }
                        let code = decode_body(&mut r, body_end)?;
                        m.funcs.push(Func { ty: *ty as usize, locals, code });
                        bodies += 1;
                    }
                }
                other => return Err(format!("section {} is not implemented by the test VM", other)),
            }
            if r.pos != end {
                return Err(format!("section {} has the wrong size", id));
            }
        }
        if bodies != func_types.len() {
            return Err("functions are declared but have no code".into());
        }
        m.validate()?;
        Ok(m)
    }

    pub fn function_exports(&self) -> Vec<String> {
        let mut names: Vec<String> = self.exports.iter().filter(|(_, (kind, _))| *kind == 0).map(|(n, _)| n.clone()).collect();
        names.sort();
        names
    }

    /// Parameter and result types of an exported function.
    pub fn signature(&self, name: &str) -> Option<(Vec<VT>, Vec<VT>)> {
        match self.exports.get(name) {
            Some((0, index)) => Some(self.types[self.funcs[*index as usize].ty].clone()),
            _ => None,
        }
    }

    pub fn function_count(&self) -> usize {
        self.funcs.len()
    }

    // ------------------------------------------------------- validation

    fn validate(&self) -> Result<(), String> {
        for (name, (kind, index)) in &self.exports {
            let limit = if *kind == 0 { self.funcs.len() } else { self.globals.len() };
            if *index as usize >= limit {
                return Err(format!("export `{}` refers to something that does not exist", name));
            }
        }
        for (i, f) in self.funcs.iter().enumerate() {
            if f.ty >= self.types.len() {
                return Err(format!("function {} has an unknown type", i));
            }
            self.validate_func(f).map_err(|e| format!("function {} ({}): {}", i, self.function_names.get(&(i as u32)).map(String::as_str).unwrap_or("?"), e))?;
        }
        Ok(())
    }

    /// The validation algorithm from the appendix of the WebAssembly specification.
    fn validate_func(&self, f: &Func) -> Result<(), String> {
        struct Frame {
            is_loop: bool,
            is_if: bool,
            has_else: bool,
            result: Option<VT>,
            height: usize,
            unreachable: bool,
        }
        struct V {
            vals: Vec<Option<VT>>,
            ctrl: Vec<Frame>,
        }
        impl V {
            fn push(&mut self, t: VT) {
                self.vals.push(Some(t));
            }
            fn pop(&mut self) -> Result<Option<VT>, String> {
                let frame = self.ctrl.last().ok_or("an instruction follows the end of the function")?;
                if self.vals.len() == frame.height {
                    if frame.unreachable {
                        return Ok(None);
                    }
                    return Err("the operand stack is empty".into());
                }
                Ok(self.vals.pop().unwrap())
            }
            fn expect(&mut self, want: VT) -> Result<(), String> {
                match self.pop()? {
                    Some(got) if got != want => Err(format!("expected {:?} on the stack, found {:?}", want, got)),
                    _ => Ok(()),
                }
            }
            fn enter(&mut self, is_loop: bool, is_if: bool, has_else: bool, result: Option<VT>) {
                self.ctrl.push(Frame { is_loop, is_if, has_else, result, height: self.vals.len(), unreachable: false });
            }
            fn leave(&mut self) -> Result<Frame, String> {
                let result = self.ctrl.last().ok_or("`end` without a block")?.result;
                if let Some(t) = result {
                    self.expect(t)?;
                }
                let frame = self.ctrl.pop().unwrap();
                if self.vals.len() != frame.height {
                    return Err("values are left on the stack at the end of a block".into());
                }
                Ok(frame)
            }
            fn unreachable(&mut self) {
                let frame = self.ctrl.last_mut().unwrap();
                self.vals.truncate(frame.height);
                frame.unreachable = true;
            }
            /// The types a branch to label `n` must supply.
            fn label(&self, n: u32) -> Result<Option<VT>, String> {
                let i = self.ctrl.len().checked_sub(1 + n as usize).ok_or("a branch targets a block that does not exist")?;
                let frame = &self.ctrl[i];
                Ok(if frame.is_loop { None } else { frame.result })
            }
        }

        let (params, results) = &self.types[f.ty];
        let locals: Vec<VT> = params.iter().chain(f.locals.iter()).copied().collect();
        let local = |i: u32| locals.get(i as usize).copied().ok_or_else(|| format!("local {} does not exist", i));
        let mut v = V { vals: Vec::new(), ctrl: Vec::new() };
        v.enter(false, false, false, results.first().copied());
        for (pc, ins) in f.code.iter().enumerate() {
            if v.ctrl.is_empty() {
                return Err("an instruction follows the end of the function".into());
            }
            let step: Result<(), String> = (|| {
                match *ins {
                    Instr::Unreachable => v.unreachable(),
                    Instr::Block(bt, _) => v.enter(false, false, false, bt),
                    Instr::Loop(bt) => v.enter(true, false, false, bt),
                    Instr::If(bt, _, _) => {
                        v.expect(VT::I32)?;
                        v.enter(false, true, false, bt);
                    }
                    Instr::Else(_) => {
                        let frame = v.leave()?;
                        if !frame.is_if || frame.has_else {
                            return Err("`else` does not belong to an `if`".into());
                        }
                        v.enter(false, true, true, frame.result);
                    }
                    Instr::End => {
                        let frame = v.leave()?;
                        if frame.is_if && !frame.has_else && frame.result.is_some() {
                            return Err("an `if` with a result needs an `else`".into());
                        }
                        if let Some(t) = frame.result {
                            if !v.ctrl.is_empty() {
                                v.push(t);
                            }
                        }
                    }
                    Instr::Br(n) => {
                        if let Some(t) = v.label(n)? {
                            v.expect(t)?;
                        }
                        v.unreachable();
                    }
                    Instr::BrIf(n) => {
                        v.expect(VT::I32)?;
                        if let Some(t) = v.label(n)? {
                            v.expect(t)?;
                            v.push(t);
                        }
                    }
                    Instr::Return => {
                        if let Some(t) = results.first() {
                            v.expect(*t)?;
                        }
                        v.unreachable();
                    }
                    Instr::Call(i) => {
                        let callee = self.funcs.get(i as usize).ok_or_else(|| format!("call to function {} which does not exist", i))?;
                        let (p, r) = &self.types[callee.ty];
                        for t in p.iter().rev() {
                            v.expect(*t)?;
                        }
                        for t in r {
                            v.push(*t);
                        }
                    }
                    Instr::Drop => {
                        v.pop()?;
                    }
                    Instr::Select => {
                        v.expect(VT::I32)?;
                        let a = v.pop()?;
                        let b = v.pop()?;
                        match (a, b) {
                            (Some(x), Some(y)) if x != y => return Err("`select` operands have different types".into()),
                            _ => v.vals.push(a.or(b)),
                        }
                    }
                    Instr::LocalGet(i) => v.push(local(i)?),
                    Instr::LocalSet(i) => v.expect(local(i)?)?,
                    Instr::LocalTee(i) => {
                        let t = local(i)?;
                        v.expect(t)?;
                        v.push(t);
                    }
                    Instr::GlobalGet(i) => v.push(self.globals.get(i as usize).ok_or("unknown global")?.0),
                    Instr::GlobalSet(i) => {
                        let (t, mutable, _) = *self.globals.get(i as usize).ok_or("unknown global")?;
                        if !mutable {
                            return Err("assignment to an immutable global".into());
                        }
                        v.expect(t)?;
                    }
                    Instr::I32Const(_) => v.push(VT::I32),
                    Instr::I64Const(_) => v.push(VT::I64),
                    Instr::F64Const(_) => v.push(VT::F64),
                    Instr::Num(op) => {
                        let (ins, out) = num_sig(op).unwrap();
                        for t in ins.iter().rev() {
                            v.expect(*t)?;
                        }
                        v.push(out);
                    }
                }
                Ok(())
            })();
            step.map_err(|e| format!("instruction {} ({:?}): {}", pc, ins, e))?;
        }
        if !v.ctrl.is_empty() {
            return Err("the function body is not closed".into());
        }
        Ok(())
    }
}

// --------------------------------------------------------------- execution

pub struct Instance {
    module: Module,
    globals: Vec<Val>,
    /// Instructions executed by the current call, and the budget after which it is stopped.
    pub steps: u64,
    pub step_limit: u64,
}

const MAX_CALL_DEPTH: u32 = 20_000;

struct Label {
    /// Where a branch to this label continues.
    target: usize,
    is_loop: bool,
    height: usize,
    arity: usize,
}

impl Instance {
    pub fn new(module: Module) -> Instance {
        let globals = module.globals.iter().map(|(_, _, init)| *init).collect();
        Instance { module, globals, steps: 0, step_limit: u64::MAX }
    }

    pub fn module(&self) -> &Module {
        &self.module
    }

    pub fn global(&self, name: &str) -> Option<Val> {
        match self.module.exports.get(name) {
            Some((3, index)) => Some(self.globals[*index as usize]),
            _ => None,
        }
    }

    /// Put every global back to its initial value (what a host does before the next call).
    pub fn reset_globals(&mut self) {
        self.globals = self.module.globals.iter().map(|(_, _, init)| *init).collect();
    }

    /// Call an exported function.
    pub fn call(&mut self, name: &str, args: &[Val]) -> Result<Option<Val>, Trap> {
        let index = match self.module.exports.get(name) {
            Some((0, index)) => *index,
            _ => panic!("the module does not export a function named `{}`", name),
        };
        let (params, _) = &self.module.types[self.module.funcs[index as usize].ty];
        let got: Vec<VT> = args.iter().map(|a| a.ty()).collect();
        assert_eq!(&got, params, "wrong argument types in a call to `{}`", name);
        self.steps = 0;
        self.invoke(index, args.to_vec(), 0)
    }

    fn invoke(&mut self, index: u32, args: Vec<Val>, depth: u32) -> Result<Option<Val>, Trap> {
        if depth > MAX_CALL_DEPTH {
            return Err(Trap::CallStackExhausted);
        }
        // The module is immutable while it runs; take the pieces by pointer-free indexing.
        let nresults = self.module.types[self.module.funcs[index as usize].ty].1.len();
        let mut locals = args;
        locals.extend(self.module.funcs[index as usize].locals.iter().map(|t| Val::zero(*t)));
        let mut stack: Vec<Val> = Vec::new();
        let mut labels: Vec<Label> = Vec::new();
        let mut pc = 0usize;
        loop {
            self.steps += 1;
            if self.steps > self.step_limit {
                return Err(Trap::StepLimit);
            }
            let ins = self.module.funcs[index as usize].code[pc];
            pc += 1;
            match ins {
                Instr::Unreachable => return Err(Trap::Unreachable),
                Instr::Block(bt, end) => labels.push(Label { target: end + 1, is_loop: false, height: stack.len(), arity: bt.is_some() as usize }),
                Instr::Loop(_) => labels.push(Label { target: pc, is_loop: true, height: stack.len(), arity: 0 }),
                Instr::If(bt, els, end) => {
                    let Some(Val::I32(c)) = stack.pop() else { unreachable!() };
                    if c != 0 {
                        labels.push(Label { target: end + 1, is_loop: false, height: stack.len(), arity: bt.is_some() as usize });
                    } else if els != end {
                        labels.push(Label { target: end + 1, is_loop: false, height: stack.len(), arity: bt.is_some() as usize });
                        pc = els + 1;
                    } else {
                        pc = end + 1;
                    }
                }
                // Reached by falling out of the `then` branch.
                Instr::Else(end) => {
                    labels.pop();
                    pc = end + 1;
                }
                Instr::End => {
                    if labels.pop().is_none() {
                        return Ok(if nresults == 1 { stack.pop() } else { None });
                    }
                }
                Instr::Br(n) => pc = Self::branch(&mut labels, &mut stack, n),
                Instr::BrIf(n) => {
                    let Some(Val::I32(c)) = stack.pop() else { unreachable!() };
                    if c != 0 {
                        pc = Self::branch(&mut labels, &mut stack, n);
                    }
                }
                Instr::Return => return Ok(if nresults == 1 { stack.pop() } else { None }),
                Instr::Call(callee) => {
                    let nparams = self.module.types[self.module.funcs[callee as usize].ty].0.len();
                    let args = stack.split_off(stack.len() - nparams);
                    if let Some(v) = self.invoke(callee, args, depth + 1)? {
                        stack.push(v);
                    }
                }
                Instr::Drop => {
                    stack.pop();
                }
                Instr::Select => {
                    let Some(Val::I32(c)) = stack.pop() else { unreachable!() };
                    let b = stack.pop().unwrap();
                    let a = stack.pop().unwrap();
                    stack.push(if c != 0 { a } else { b });
                }
                Instr::LocalGet(i) => stack.push(locals[i as usize]),
                Instr::LocalSet(i) => locals[i as usize] = stack.pop().unwrap(),
                Instr::LocalTee(i) => locals[i as usize] = *stack.last().unwrap(),
                Instr::GlobalGet(i) => stack.push(self.globals[i as usize]),
                Instr::GlobalSet(i) => self.globals[i as usize] = stack.pop().unwrap(),
                Instr::I32Const(v) => stack.push(Val::I32(v)),
                Instr::I64Const(v) => stack.push(Val::I64(v)),
                Instr::F64Const(v) => stack.push(Val::F64(v)),
                Instr::Num(op) => numeric(op, &mut stack)?,
            }
        }
    }

    /// Take a branch to label `n`; returns the new program counter.
    fn branch(labels: &mut Vec<Label>, stack: &mut Vec<Val>, n: u32) -> usize {
        let i = labels.len() - 1 - n as usize;
        let (target, is_loop, height, arity) = (labels[i].target, labels[i].is_loop, labels[i].height, labels[i].arity);
        let carried = stack.split_off(stack.len() - arity);
        stack.truncate(height);
        stack.extend(carried);
        // A loop label stays open (we are back at its top); a block is left.
        labels.truncate(if is_loop { i + 1 } else { i });
        target
    }
}

fn numeric(op: u8, stack: &mut Vec<Val>) -> Result<(), Trap> {
    let (ins, _) = num_sig(op).unwrap();
    let b = if ins.len() == 2 { stack.pop() } else { None };
    let a = stack.pop().unwrap();
    let flag = |c: bool| Val::I32(c as i32);
    let out = match (a, b) {
        (Val::I32(x), None) => match op {
            0x45 => flag(x == 0),
            0x67 => Val::I32(x.leading_zeros() as i32),
            0x68 => Val::I32(x.trailing_zeros() as i32),
            0x69 => Val::I32(x.count_ones() as i32),
            0xAC => Val::I64(x as i64),
            0xAD => Val::I64(x as u32 as i64),
            0xB7 => Val::F64(x as f64),
            0xB8 => Val::F64(x as u32 as f64),
            _ => unreachable!(),
        },
        (Val::I32(x), Some(Val::I32(y))) => {
            let (ux, uy) = (x as u32, y as u32);
            match op {
                0x46 => flag(x == y),
                0x47 => flag(x != y),
                0x48 => flag(x < y),
                0x49 => flag(ux < uy),
                0x4A => flag(x > y),
                0x4B => flag(ux > uy),
                0x4C => flag(x <= y),
                0x4D => flag(ux <= uy),
                0x4E => flag(x >= y),
                0x4F => flag(ux >= uy),
                0x6A => Val::I32(x.wrapping_add(y)),
                0x6B => Val::I32(x.wrapping_sub(y)),
                0x6C => Val::I32(x.wrapping_mul(y)),
                0x6D => {
                    if y == 0 {
                        return Err(Trap::DivideByZero);
                    }
                    Val::I32(x.checked_div(y).ok_or(Trap::IntegerOverflow)?)
                }
                0x6E => {
                    if y == 0 {
                        return Err(Trap::DivideByZero);
                    }
                    Val::I32((ux / uy) as i32)
                }
                0x6F => {
                    if y == 0 {
                        return Err(Trap::DivideByZero);
                    }
                    Val::I32(x.wrapping_rem(y))
                }
                0x70 => {
                    if y == 0 {
                        return Err(Trap::DivideByZero);
                    }
                    Val::I32((ux % uy) as i32)
                }
                0x71 => Val::I32(x & y),
                0x72 => Val::I32(x | y),
                0x73 => Val::I32(x ^ y),
                0x74 => Val::I32(x.wrapping_shl(uy)),
                0x75 => Val::I32(x.wrapping_shr(uy)),
                0x76 => Val::I32(ux.wrapping_shr(uy) as i32),
                0x77 => Val::I32(x.rotate_left(uy & 31)),
                0x78 => Val::I32(x.rotate_right(uy & 31)),
                _ => unreachable!(),
            }
        }
        (Val::I64(x), None) => match op {
            0x50 => flag(x == 0),
            0x79 => Val::I64(x.leading_zeros() as i64),
            0x7A => Val::I64(x.trailing_zeros() as i64),
            0x7B => Val::I64(x.count_ones() as i64),
            0xA7 => Val::I32(x as i32),
            0xB9 => Val::F64(x as f64),
            0xBA => Val::F64(x as u64 as f64),
            0xBF => Val::F64(f64::from_bits(x as u64)),
            _ => unreachable!(),
        },
        (Val::I64(x), Some(Val::I64(y))) => {
            let (ux, uy) = (x as u64, y as u64);
            match op {
                0x51 => flag(x == y),
                0x52 => flag(x != y),
                0x53 => flag(x < y),
                0x54 => flag(ux < uy),
                0x55 => flag(x > y),
                0x56 => flag(ux > uy),
                0x57 => flag(x <= y),
                0x58 => flag(ux <= uy),
                0x59 => flag(x >= y),
                0x5A => flag(ux >= uy),
                0x7C => Val::I64(x.wrapping_add(y)),
                0x7D => Val::I64(x.wrapping_sub(y)),
                0x7E => Val::I64(x.wrapping_mul(y)),
                0x7F => {
                    if y == 0 {
                        return Err(Trap::DivideByZero);
                    }
                    Val::I64(x.checked_div(y).ok_or(Trap::IntegerOverflow)?)
                }
                0x80 => {
                    if y == 0 {
                        return Err(Trap::DivideByZero);
                    }
                    Val::I64((ux / uy) as i64)
                }
                0x81 => {
                    if y == 0 {
                        return Err(Trap::DivideByZero);
                    }
                    Val::I64(x.wrapping_rem(y))
                }
                0x82 => {
                    if y == 0 {
                        return Err(Trap::DivideByZero);
                    }
                    Val::I64((ux % uy) as i64)
                }
                0x83 => Val::I64(x & y),
                0x84 => Val::I64(x | y),
                0x85 => Val::I64(x ^ y),
                0x86 => Val::I64(x.wrapping_shl(uy as u32)),
                0x87 => Val::I64(x.wrapping_shr(uy as u32)),
                0x88 => Val::I64(ux.wrapping_shr(uy as u32) as i64),
                0x89 => Val::I64(x.rotate_left((uy & 63) as u32)),
                0x8A => Val::I64(x.rotate_right((uy & 63) as u32)),
                _ => unreachable!(),
            }
        }
        (Val::F64(x), None) => match op {
            0x99 => Val::F64(x.abs()),
            0x9A => Val::F64(-x),
            0x9B => Val::F64(x.ceil()),
            0x9C => Val::F64(x.floor()),
            0x9D => Val::F64(x.trunc()),
            0x9E => Val::F64(x.round_ties_even()),
            0x9F => Val::F64(x.sqrt()),
            0xAA | 0xAB | 0xB0 | 0xB1 => {
                if x.is_nan() {
                    return Err(Trap::InvalidConversion);
                }
                let t = x.trunc();
                let (lo, hi) = match op {
                    0xAA => (-2147483648.0, 2147483648.0),
                    0xAB => (0.0, 4294967296.0),
                    0xB0 => (-9223372036854775808.0, 9223372036854775808.0),
                    _ => (0.0, 18446744073709551616.0),
                };
                if !(t >= lo && t < hi) {
                    return Err(Trap::IntegerOverflow);
                }
                match op {
                    0xAA => Val::I32(t as i32),
                    0xAB => Val::I32(t as u32 as i32),
                    0xB0 => Val::I64(t as i64),
                    _ => Val::I64(t as u64 as i64),
                }
            }
            0xBD => Val::I64(x.to_bits() as i64),
            _ => unreachable!(),
        },
        (Val::F64(x), Some(Val::F64(y))) => match op {
            0x61 => flag(x == y),
            0x62 => flag(x != y),
            0x63 => flag(x < y),
            0x64 => flag(x > y),
            0x65 => flag(x <= y),
            0x66 => flag(x >= y),
            0xA0 => Val::F64(x + y),
            0xA1 => Val::F64(x - y),
            0xA2 => Val::F64(x * y),
            0xA3 => Val::F64(x / y),
            0xA4 => Val::F64(if x.is_nan() || y.is_nan() {
                f64::NAN
            } else if x == y {
                if x.is_sign_negative() { x } else { y }
            } else {
                x.min(y)
            }),
            0xA5 => Val::F64(if x.is_nan() || y.is_nan() {
                f64::NAN
            } else if x == y {
                if x.is_sign_positive() { x } else { y }
            } else {
                x.max(y)
            }),
            0xA6 => Val::F64(x.copysign(y)),
            _ => unreachable!(),
        },
        _ => unreachable!("the validator accepted an ill-typed instruction"),
    };
    stack.push(out);
    Ok(())
}
