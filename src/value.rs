//! Runtime values.
//!
//! Iris has *value semantics*: assignment and argument passing behave as
//! copies. Under the hood every aggregate is an `Arc` that is shared until
//! someone mutates it (copy-on-write via `Arc::make_mut`). Consequences:
//! no aliasing bugs, no reference cycles (so plain reference counting is a
//! complete memory manager — no GC pauses), every value can be compared,
//! hashed, serialized and sent to another thread safely.

use crate::types::Meta;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub enum Value {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Arc<str>),
    List(Arc<Vec<Value>>),
    Tuple(Arc<Vec<Value>>),
    Dict(Arc<Dict>),
    Set(Arc<Dict>),
    Obj(Arc<Obj>),
    Enum(Arc<EnumVal>),
    Ok(Arc<Value>),
    Err(Arc<Value>),
    Func(Arc<Closure>),
    Task(Arc<TaskCell>),
}

#[derive(Clone)]
pub struct Obj {
    pub class: u32,
    pub fields: Vec<Value>,
}

#[derive(Clone)]
pub struct EnumVal {
    pub enum_id: u32,
    pub variant: u32,
    pub fields: Vec<Value>,
}

pub struct Closure {
    pub func: u32,
    pub captures: Vec<Value>,
}

/// Result of a finished task: a value, or a trap message.
pub type TaskResult = Result<Value, String>;

pub enum TaskState {
    Running(std::thread::JoinHandle<TaskResult>),
    Done(TaskResult),
}

pub struct TaskCell {
    pub state: Mutex<Option<TaskState>>,
}

/// Insertion-ordered hash map (Python `dict` semantics). Also backs `set`.
#[derive(Clone, Default)]
pub struct Dict {
    entries: Vec<(Value, Value)>,
    index: HashMap<Value, usize>,
}

impl Dict {
    pub fn new() -> Dict {
        Dict::default()
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn get(&self, k: &Value) -> Option<&Value> {
        self.index.get(k).map(|&i| &self.entries[i].1)
    }
    pub fn get_mut(&mut self, k: &Value) -> Option<&mut Value> {
        match self.index.get(k) {
            Some(&i) => Some(&mut self.entries[i].1),
            None => None,
        }
    }
    pub fn contains(&self, k: &Value) -> bool {
        self.index.contains_key(k)
    }
    pub fn insert(&mut self, k: Value, v: Value) -> Option<Value> {
        if let Some(&i) = self.index.get(&k) {
            return Some(std::mem::replace(&mut self.entries[i].1, v));
        }
        self.index.insert(k.clone(), self.entries.len());
        self.entries.push((k, v));
        None
    }
    pub fn remove(&mut self, k: &Value) -> Option<Value> {
        let i = self.index.remove(k)?;
        let (_, v) = self.entries.remove(i);
        for (_, slot) in self.index.iter_mut() {
            if *slot > i {
                *slot -= 1;
            }
        }
        Some(v)
    }
    pub fn clear(&mut self) {
        self.entries.clear();
        self.index.clear();
    }
    pub fn iter(&self) -> impl Iterator<Item = &(Value, Value)> {
        self.entries.iter()
    }
    pub fn keys(&self) -> impl Iterator<Item = &Value> {
        self.entries.iter().map(|(k, _)| k)
    }
    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.entries.iter().map(|(_, v)| v)
    }
    pub fn from_pairs(pairs: Vec<(Value, Value)>) -> Dict {
        let mut d = Dict::new();
        for (k, v) in pairs {
            d.insert(k, v);
        }
        d
    }
    pub fn from_keys(keys: impl IntoIterator<Item = Value>) -> Dict {
        let mut d = Dict::new();
        for k in keys {
            d.insert(k, Value::None);
        }
        d
    }
}

impl Value {
    pub fn str(s: impl AsRef<str>) -> Value {
        Value::Str(Arc::from(s.as_ref()))
    }
    pub fn list(items: Vec<Value>) -> Value {
        Value::List(Arc::new(items))
    }
    pub fn tuple(items: Vec<Value>) -> Value {
        Value::Tuple(Arc::new(items))
    }
    pub fn dict(d: Dict) -> Value {
        Value::Dict(Arc::new(d))
    }
    pub fn set(d: Dict) -> Value {
        Value::Set(Arc::new(d))
    }
    pub fn ok(v: Value) -> Value {
        Value::Ok(Arc::new(v))
    }
    pub fn err(v: Value) -> Value {
        Value::Err(Arc::new(v))
    }
    pub fn obj(class: u32, fields: Vec<Value>) -> Value {
        Value::Obj(Arc::new(Obj { class, fields }))
    }
    pub fn str_list(items: impl IntoIterator<Item = String>) -> Value {
        Value::list(items.into_iter().map(Value::str).collect())
    }
    pub fn str_dict(pairs: impl IntoIterator<Item = (String, String)>) -> Value {
        Value::dict(Dict::from_pairs(pairs.into_iter().map(|(k, v)| (Value::str(k), Value::str(v))).collect()))
    }

    pub fn as_str(&self) -> &str {
        match self {
            Value::Str(s) => s,
            _ => "",
        }
    }
    pub fn as_int(&self) -> i64 {
        match self {
            Value::Int(i) => *i,
            Value::Float(f) => *f as i64,
            Value::Bool(b) => *b as i64,
            _ => 0,
        }
    }
    pub fn as_float(&self) -> f64 {
        match self {
            Value::Float(f) => *f,
            Value::Int(i) => *i as f64,
            _ => 0.0,
        }
    }
    pub fn as_bool(&self) -> bool {
        matches!(self, Value::Bool(true))
    }
    pub fn is_none(&self) -> bool {
        matches!(self, Value::None)
    }
    pub fn as_list(&self) -> &[Value] {
        match self {
            Value::List(v) | Value::Tuple(v) => v,
            _ => &[],
        }
    }
    pub fn field(&self, i: usize) -> Value {
        match self {
            Value::Obj(o) => o.fields.get(i).cloned().unwrap_or(Value::None),
            Value::Enum(e) => e.fields.get(i).cloned().unwrap_or(Value::None),
            Value::Tuple(t) => t.get(i).cloned().unwrap_or(Value::None),
            _ => Value::None,
        }
    }

    /// Runtime truthiness: non-empty collections/strings, non-None values.
    pub fn truthy(&self) -> bool {
        match self {
            Value::None => false,
            Value::Bool(b) => *b,
            Value::Int(i) => *i != 0,
            Value::Float(f) => *f != 0.0,
            Value::Str(s) => !s.is_empty(),
            Value::List(v) | Value::Tuple(v) => !v.is_empty(),
            Value::Dict(d) | Value::Set(d) => !d.is_empty(),
            _ => true,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Value::None => "None",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Str(_) => "str",
            Value::List(_) => "list",
            Value::Tuple(_) => "tuple",
            Value::Dict(_) => "dict",
            Value::Set(_) => "set",
            Value::Obj(_) => "object",
            Value::Enum(_) => "enum",
            Value::Ok(_) => "Ok",
            Value::Err(_) => "Err",
            Value::Func(_) => "function",
            Value::Task(_) => "Task",
        }
    }
}

impl Default for Value {
    fn default() -> Value {
        Value::None
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::None, Value::None) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a == b || (a.is_nan() && b.is_nan()),
            (Value::Int(a), Value::Float(b)) | (Value::Float(b), Value::Int(a)) => (*a as f64) == *b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::List(a), Value::List(b)) | (Value::Tuple(a), Value::Tuple(b)) => Arc::ptr_eq(a, b) || a == b,
            (Value::Dict(a), Value::Dict(b)) => {
                Arc::ptr_eq(a, b) || (a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).map(|bv| bv == v).unwrap_or(false)))
            }
            (Value::Set(a), Value::Set(b)) => Arc::ptr_eq(a, b) || (a.len() == b.len() && a.keys().all(|k| b.contains(k))),
            (Value::Obj(a), Value::Obj(b)) => Arc::ptr_eq(a, b) || (a.class == b.class && a.fields == b.fields),
            (Value::Enum(a), Value::Enum(b)) => a.enum_id == b.enum_id && a.variant == b.variant && a.fields == b.fields,
            (Value::Ok(a), Value::Ok(b)) | (Value::Err(a), Value::Err(b)) => a == b,
            (Value::Func(a), Value::Func(b)) => Arc::ptr_eq(a, b),
            (Value::Task(a), Value::Task(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for Value {}

impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Value::None => 0u8.hash(state),
            Value::Bool(b) => {
                1u8.hash(state);
                b.hash(state)
            }
            Value::Int(i) => {
                2u8.hash(state);
                i.hash(state)
            }
            Value::Float(f) => {
                // Hash consistently with Int/Float cross equality.
                if f.fract() == 0.0 && f.abs() < 9.0e18 {
                    2u8.hash(state);
                    (*f as i64).hash(state)
                } else {
                    3u8.hash(state);
                    f.to_bits().hash(state)
                }
            }
            Value::Str(s) => {
                4u8.hash(state);
                s.hash(state)
            }
            Value::List(v) | Value::Tuple(v) => {
                5u8.hash(state);
                for x in v.iter() {
                    x.hash(state);
                }
            }
            Value::Dict(d) | Value::Set(d) => {
                6u8.hash(state);
                d.len().hash(state);
            }
            Value::Obj(o) => {
                7u8.hash(state);
                o.class.hash(state);
                for x in &o.fields {
                    x.hash(state);
                }
            }
            Value::Enum(e) => {
                8u8.hash(state);
                e.enum_id.hash(state);
                e.variant.hash(state);
                for x in &e.fields {
                    x.hash(state);
                }
            }
            Value::Ok(v) => {
                9u8.hash(state);
                v.hash(state)
            }
            Value::Err(v) => {
                10u8.hash(state);
                v.hash(state)
            }
            Value::Func(f) => (Arc::as_ptr(f) as usize).hash(state),
            Value::Task(t) => (Arc::as_ptr(t) as usize).hash(state),
        }
    }
}

/// Ordering for `<`, `sorted`, `min`, `max`. `None` when not comparable.
pub fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Some(x.cmp(y)),
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(y),
        (Value::Int(x), Value::Float(y)) => (*x as f64).partial_cmp(y),
        (Value::Float(x), Value::Int(y)) => x.partial_cmp(&(*y as f64)),
        (Value::Str(x), Value::Str(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::None, Value::None) => Some(Ordering::Equal),
        (Value::None, _) => Some(Ordering::Less),
        (_, Value::None) => Some(Ordering::Greater),
        (Value::List(x), Value::List(y)) | (Value::Tuple(x), Value::Tuple(y)) => {
            for (p, q) in x.iter().zip(y.iter()) {
                match compare(p, q)? {
                    Ordering::Equal => continue,
                    other => return Some(other),
                }
            }
            Some(x.len().cmp(&y.len()))
        }
        (Value::Enum(x), Value::Enum(y)) if x.enum_id == y.enum_id => Some(x.variant.cmp(&y.variant)),
        _ => None,
    }
}

/// Python-style float text: `1.0`, `0.1`, `1e+16`, `nan`, `inf`.
pub fn fmt_float(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let abs = f.abs();
    if abs != 0.0 && (abs >= 1e16 || abs < 1e-4) {
        let s = format!("{:e}", f);
        // Rust: 1e16 / 1.5e-7  ->  Python: 1e+16 / 1.5e-07
        if let Some(pos) = s.find('e') {
            let (mant, exp) = s.split_at(pos);
            let exp = &exp[1..];
            let (sign, digits) = if let Some(d) = exp.strip_prefix('-') { ('-', d) } else { ('+', exp) };
            return format!("{}e{}{:0>2}", mant, sign, digits);
        }
        return s;
    }
    if f == f.trunc() {
        return format!("{:.1}", f);
    }
    format!("{}", f)
}

fn quote_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    out.push(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// `str(v)` when `repr` is false, `repr(v)` when true. Strings nested inside
/// containers are always shown quoted, as in Python.
pub fn display(v: &Value, meta: &Meta, repr: bool) -> String {
    let mut out = String::new();
    write_value(&mut out, v, meta, repr);
    out
}

fn write_seq(out: &mut String, items: &[Value], meta: &Meta) {
    for (i, x) in items.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write_value(out, x, meta, true);
    }
}

fn write_value(out: &mut String, v: &Value, meta: &Meta, repr: bool) {
    match v {
        Value::None => out.push_str("None"),
        Value::Bool(b) => out.push_str(if *b { "True" } else { "False" }),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::Float(f) => out.push_str(&fmt_float(*f)),
        Value::Str(s) => {
            if repr {
                out.push_str(&quote_str(s))
            } else {
                out.push_str(s)
            }
        }
        Value::List(items) => {
            out.push('[');
            write_seq(out, items, meta);
            out.push(']');
        }
        Value::Tuple(items) => {
            out.push('(');
            write_seq(out, items, meta);
            if items.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        Value::Dict(d) => {
            out.push('{');
            for (i, (k, val)) in d.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_value(out, k, meta, true);
                out.push_str(": ");
                write_value(out, val, meta, true);
            }
            out.push('}');
        }
        Value::Set(d) => {
            if d.is_empty() {
                out.push_str("set()");
            } else {
                out.push('{');
                for (i, k) in d.keys().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_value(out, k, meta, true);
                }
                out.push('}');
            }
        }
        Value::Obj(o) => {
            let info = meta.classes.get(o.class as usize);
            out.push_str(info.map(|c| c.name.as_str()).unwrap_or("object"));
            out.push('(');
            for (i, f) in o.fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                if let Some(name) = info.and_then(|c| c.fields.get(i)).map(|f| f.name.as_str()) {
                    out.push_str(name);
                    out.push('=');
                }
                write_value(out, f, meta, true);
            }
            out.push(')');
        }
        Value::Enum(e) => {
            let info = meta.enums.get(e.enum_id as usize);
            let var = info.and_then(|en| en.variants.get(e.variant as usize));
            out.push_str(info.map(|c| c.name.as_str()).unwrap_or("enum"));
            out.push('.');
            out.push_str(var.map(|v| v.name.as_str()).unwrap_or("?"));
            if !e.fields.is_empty() {
                out.push('(');
                for (i, f) in e.fields.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    if let Some((name, _)) = var.and_then(|v| v.fields.get(i)) {
                        out.push_str(name);
                        out.push('=');
                    }
                    write_value(out, f, meta, true);
                }
                out.push(')');
            }
        }
        Value::Ok(v) => {
            out.push_str("Ok(");
            write_value(out, v, meta, true);
            out.push(')');
        }
        Value::Err(v) => {
            out.push_str("Err(");
            write_value(out, v, meta, true);
            out.push(')');
        }
        Value::Func(_) => out.push_str("<function>"),
        Value::Task(_) => out.push_str("<task>"),
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&display(self, &Meta::default(), true))
    }
}
