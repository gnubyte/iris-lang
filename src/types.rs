//! Static types and the program-wide metadata (classes, enums) shared by the
//! checker and the runtime.

use crate::ir::CExpr;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum Type {
    Int,
    Float,
    Bool,
    Str,
    NoneT,
    /// Type of expressions that never produce a value.
    Never,
    /// Error recovery: compatible with everything, never reported twice.
    Unknown,
    /// Dynamic JSON value.
    Json,
    List(Arc<Type>),
    Set(Arc<Type>),
    Dict(Arc<Type>, Arc<Type>),
    Tuple(Arc<Vec<Type>>),
    Option(Arc<Type>),
    Result(Arc<Type>),
    Task(Arc<Type>),
    Fn(Arc<Vec<Type>>, Arc<Type>),
    /// A class and its type arguments (empty unless the class is generic: `Stack[int]`).
    Class(u32, Arc<Vec<Type>>),
    /// An enum and its type arguments (empty unless the enum is generic: `Maybe[str]`).
    Enum(u32, Arc<Vec<Type>>),
    /// An interface: any class or enum that provides its methods.
    Iface(u32),
    /// Inference variable.
    Var(u32),
    /// Generic parameter inside a generic signature.
    Param(u32),
}

impl Type {
    pub fn list(t: Type) -> Type {
        Type::List(Arc::new(t))
    }
    pub fn set(t: Type) -> Type {
        Type::Set(Arc::new(t))
    }
    pub fn dict(k: Type, v: Type) -> Type {
        Type::Dict(Arc::new(k), Arc::new(v))
    }
    pub fn tuple(ts: Vec<Type>) -> Type {
        Type::Tuple(Arc::new(ts))
    }
    pub fn option(t: Type) -> Type {
        match t {
            Type::Option(_) | Type::NoneT | Type::Unknown => t,
            other => Type::Option(Arc::new(other)),
        }
    }
    pub fn result(t: Type) -> Type {
        Type::Result(Arc::new(t))
    }
    pub fn task(t: Type) -> Type {
        Type::Task(Arc::new(t))
    }
    pub fn func(params: Vec<Type>, ret: Type) -> Type {
        Type::Fn(Arc::new(params), Arc::new(ret))
    }
    /// A class without type arguments.
    pub fn class(id: u32) -> Type {
        Type::Class(id, Arc::new(Vec::new()))
    }
    /// An enum without type arguments.
    pub fn enumeration(id: u32) -> Type {
        Type::Enum(id, Arc::new(Vec::new()))
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, Type::Int | Type::Float)
    }

    /// Does the type mention an unresolved inference variable?
    pub fn has_vars(&self) -> bool {
        match self {
            Type::Var(_) => true,
            Type::List(t) | Type::Set(t) | Type::Option(t) | Type::Result(t) | Type::Task(t) => t.has_vars(),
            Type::Dict(k, v) => k.has_vars() || v.has_vars(),
            Type::Tuple(ts) => ts.iter().any(|t| t.has_vars()),
            Type::Fn(ps, r) => ps.iter().any(|t| t.has_vars()) || r.has_vars(),
            Type::Class(_, args) | Type::Enum(_, args) => args.iter().any(|t| t.has_vars()),
            _ => false,
        }
    }

    /// Does the type mention a generic parameter (`T`)?
    pub fn has_params(&self) -> bool {
        match self {
            Type::Param(_) => true,
            Type::List(t) | Type::Set(t) | Type::Option(t) | Type::Result(t) | Type::Task(t) => t.has_params(),
            Type::Dict(k, v) => k.has_params() || v.has_params(),
            Type::Tuple(ts) => ts.iter().any(|t| t.has_params()),
            Type::Fn(ps, r) => ps.iter().any(|t| t.has_params()) || r.has_params(),
            Type::Class(_, args) | Type::Enum(_, args) => args.iter().any(|t| t.has_params()),
            _ => false,
        }
    }

    /// Does the type mention an interface?
    pub fn has_iface(&self) -> bool {
        match self {
            Type::Iface(_) => true,
            Type::List(t) | Type::Set(t) | Type::Option(t) | Type::Result(t) | Type::Task(t) => t.has_iface(),
            Type::Dict(k, v) => k.has_iface() || v.has_iface(),
            Type::Tuple(ts) => ts.iter().any(|t| t.has_iface()),
            Type::Fn(ps, r) => ps.iter().any(|t| t.has_iface()) || r.has_iface(),
            Type::Class(_, args) | Type::Enum(_, args) => args.iter().any(|t| t.has_iface()),
            _ => false,
        }
    }

    /// Replace generic parameters by the given type arguments: `list[T]` with `[int]` is `list[int]`.
    /// Parameters without an argument are left as they are.
    pub fn subst(&self, args: &[Type]) -> Type {
        if args.is_empty() {
            return self.clone();
        }
        let all = |ts: &[Type]| -> Arc<Vec<Type>> { Arc::new(ts.iter().map(|t| t.subst(args)).collect()) };
        match self {
            Type::Param(i) => args.get(*i as usize).cloned().unwrap_or_else(|| self.clone()),
            Type::List(t) => Type::list(t.subst(args)),
            Type::Set(t) => Type::set(t.subst(args)),
            // Through `Type::option`, so that `T?` with `T = int?` stays a single optional.
            Type::Option(t) => Type::option(t.subst(args)),
            Type::Result(t) => Type::result(t.subst(args)),
            Type::Task(t) => Type::task(t.subst(args)),
            Type::Dict(k, v) => Type::dict(k.subst(args), v.subst(args)),
            Type::Tuple(ts) => Type::Tuple(all(ts)),
            Type::Fn(ps, r) => Type::Fn(all(ps), Arc::new(r.subst(args))),
            Type::Class(id, targs) if !targs.is_empty() => Type::Class(*id, all(targs)),
            Type::Enum(id, targs) if !targs.is_empty() => Type::Enum(*id, all(targs)),
            other => other.clone(),
        }
    }

    pub fn show(&self, meta: &Meta) -> String {
        self.show_with(meta, &[])
    }

    /// Like `show`, naming generic parameters as the surrounding declaration does (`K`, `V`).
    pub fn show_with(&self, meta: &Meta, tparams: &[String]) -> String {
        let list = |ts: &[Type]| -> String { ts.iter().map(|t| t.show_with(meta, tparams)).collect::<Vec<_>>().join(", ") };
        let applied = |name: Option<&String>, args: &[Type]| -> String {
            let name = name.cloned().unwrap_or_else(|| "?".into());
            if args.is_empty() {
                name
            } else {
                format!("{}[{}]", name, list(args))
            }
        };
        match self {
            Type::Int => "int".into(),
            Type::Float => "float".into(),
            Type::Bool => "bool".into(),
            Type::Str => "str".into(),
            Type::NoneT => "None".into(),
            Type::Never => "Never".into(),
            Type::Unknown => "?".into(),
            Type::Json => "Json".into(),
            Type::List(t) => format!("list[{}]", t.show_with(meta, tparams)),
            Type::Set(t) => format!("set[{}]", t.show_with(meta, tparams)),
            Type::Dict(k, v) => format!("dict[{}, {}]", k.show_with(meta, tparams), v.show_with(meta, tparams)),
            Type::Tuple(ts) => format!("tuple[{}]", list(ts)),
            Type::Option(t) => match &**t {
                Type::Fn(..) => format!("({})?", t.show_with(meta, tparams)),
                _ => format!("{}?", t.show_with(meta, tparams)),
            },
            Type::Result(t) => format!("Result[{}]", t.show_with(meta, tparams)),
            Type::Task(t) => format!("Task[{}]", t.show_with(meta, tparams)),
            Type::Fn(ps, r) => format!("fn({}) -> {}", list(ps), r.show_with(meta, tparams)),
            Type::Class(id, args) => applied(meta.classes.get(*id as usize).map(|c| &c.name), args),
            Type::Enum(id, args) => applied(meta.enums.get(*id as usize).map(|c| &c.name), args),
            Type::Iface(id) => meta.ifaces.get(*id as usize).map(|i| i.name.clone()).unwrap_or_else(|| "?".into()),
            Type::Var(_) => "_".into(),
            Type::Param(i) => match tparams.get(*i as usize) {
                Some(name) if !name.is_empty() => name.clone(),
                _ => ((b'T' + (*i as u8 % 6)) as char).to_string(),
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct FieldInfo {
    pub name: String,
    pub ty: Type,
    pub default: Option<CExpr>,
}

#[derive(Clone, Debug, Default)]
pub struct ClassInfo {
    pub name: String,
    /// Names of the type parameters of a generic class (`class Stack[T]`); field types refer to them as `Type::Param(i)`.
    pub tparams: Vec<String>,
    pub fields: Vec<FieldInfo>,
    pub methods: HashMap<String, u32>,
    pub doc: Option<String>,
}

impl ClassInfo {
    pub fn field_index(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|f| f.name == name)
    }
}

#[derive(Clone, Debug)]
pub struct VariantInfo {
    pub name: String,
    pub fields: Vec<(String, Type)>,
}

#[derive(Clone, Debug, Default)]
pub struct EnumInfo {
    pub name: String,
    /// Names of the type parameters of a generic enum (`enum Maybe[T]`).
    pub tparams: Vec<String>,
    pub variants: Vec<VariantInfo>,
    pub methods: HashMap<String, u32>,
    pub doc: Option<String>,
}

impl EnumInfo {
    pub fn variant_index(&self, name: &str) -> Option<usize> {
        self.variants.iter().position(|v| v.name == name)
    }
}

#[derive(Clone, Debug)]
pub struct IfaceMethod {
    pub name: String,
    /// The function entry that holds the signature (it has no body).
    pub func: u32,
}

/// An interface: a list of method signatures. A value of an interface type is an ordinary
/// object; a method call on it is dispatched on the object's class (or enum) id.
#[derive(Clone, Debug, Default)]
pub struct IfaceInfo {
    pub name: String,
    pub methods: Vec<IfaceMethod>,
    /// Dispatch tables: per class id (and per enum id) the functions implementing `methods`,
    /// in the same order; `None` for a class that lacks one of them.
    pub class_impls: Vec<Option<Vec<u32>>>,
    pub enum_impls: Vec<Option<Vec<u32>>>,
    pub doc: Option<String>,
}

impl IfaceInfo {
    pub fn method_index(&self, name: &str) -> Option<usize> {
        self.methods.iter().position(|m| m.name == name)
    }
}

/// Class/enum/interface tables: needed to print values and types, to convert
/// values to and from JSON by type, and to dispatch interface calls.
#[derive(Clone, Debug, Default)]
pub struct Meta {
    pub classes: Vec<ClassInfo>,
    pub enums: Vec<EnumInfo>,
    pub ifaces: Vec<IfaceInfo>,
}

// Effects: what a function may do to the outside world. A bitset.
pub const FX_FS: u32 = 1;
pub const FX_NET: u32 = 2;
pub const FX_PROC: u32 = 4;
pub const FX_ENV: u32 = 8;
pub const FX_TIME: u32 = 16;
pub const FX_RAND: u32 = 32;
pub const FX_LLM: u32 = 64;
pub const FX_BROWSER: u32 = 128;
pub const FX_IO: u32 = 256;

pub const EFFECT_NAMES: &[(&str, u32)] = &[
    ("fs", FX_FS),
    ("net", FX_NET),
    ("proc", FX_PROC),
    ("env", FX_ENV),
    ("time", FX_TIME),
    ("rand", FX_RAND),
    ("llm", FX_LLM),
    ("browser", FX_BROWSER),
    ("io", FX_IO),
];

pub fn effect_bit(name: &str) -> Option<u32> {
    EFFECT_NAMES.iter().find(|(n, _)| *n == name).map(|(_, b)| *b)
}

pub fn effect_list(bits: u32) -> Vec<&'static str> {
    EFFECT_NAMES.iter().filter(|(_, b)| bits & b != 0).map(|(n, _)| *n).collect()
}

pub fn effects_show(bits: u32) -> String {
    if bits == 0 {
        "pure".to_string()
    } else {
        effect_list(bits).join(", ")
    }
}
