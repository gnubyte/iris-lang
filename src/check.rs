//! Type checker and elaborator: AST -> Core IR.
//!
//! This file holds the program-level passes (modules, declarations, effects)
//! and statement checking. Expressions and calls live in `check_expr.rs`.

use crate::ast::{self, ExprKind, StmtKind};
use crate::ir::*;
use crate::diag::{closest, Diag, Edit, Sources, Span};
use crate::parser::parse_module;
use crate::types::*;
use crate::value::Value;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub const PRELUDE: &str = include_str!("prelude.iris");

/// Built-in namespaces (`math.sqrt`, `fs.read`, ...). `random` is accepted as an alias of `rand`.
pub const NAMESPACES: &[&str] = &["math", "json", "fs", "time", "rand", "env", "proc", "http", "llm", "browser", "ui"];

#[derive(Clone, Debug)]
pub enum Item {
    Fn(FnId),
    Class(u32),
    Enum(u32),
    Goal(u32),
    Global(u32),
    Module(usize),
    Namespace(String),
    Variant(u32, u32),
    Iface(u32),
}

#[derive(Clone, Debug)]
pub struct SigParam {
    pub name: String,
    pub ty: Type,
    pub default: Option<CExpr>,
    pub default_ast: Option<ast::Expr>,
    pub is_mut: bool,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Owner {
    None,
    Class(u32),
    Enum(u32),
    Builtin(String),
    Iface(u32),
}

#[derive(Clone, Debug)]
pub struct FnSig {
    pub name: String,
    pub ntparams: u32,
    pub tparam_names: Vec<String>,
    pub params: Vec<SigParam>,
    pub ret: Type,
    pub declared_fx: u32,
    pub has_uses: bool,
    pub uses_span: Span,
    pub builtin: Option<B>,
    pub is_method: bool,
    pub def: Option<Rc<ast::FuncDef>>,
    pub module: usize,
    pub owner: Owner,
    pub span: Span,
    /// Effects are not checked against a declaration (module init, tests, closures).
    pub is_root: bool,
    pub has_ret: bool,
    pub ret_span: Span,
    /// A method signature of an interface: no body; calls are dispatched on the receiver.
    pub is_abstract: bool,
}

pub struct ModuleInfo {
    pub name: String,
    pub path: String,
    pub file: u16,
    pub ast: Rc<ast::Module>,
    pub items: HashMap<String, Item>,
    pub init_fn: FnId,
    /// Only the top-level `name = value` statements: what tests and build-time checks need.
    pub const_init_fn: FnId,
    pub is_prelude: bool,
    pub has_code: bool,
}

#[derive(Clone, Debug)]
pub struct GlobalInfo {
    pub name: String,
    pub ty: Option<Type>,
    pub module: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VarKind {
    Local,
    Param,
    MutParam,
    SelfParam,
    MutSelf,
    LoopCopy,
    Capture,
}

#[derive(Clone, Debug)]
pub struct VarInfo {
    pub root: Root,
    pub ty: Type,
    pub kind: VarKind,
    pub idx: usize,
    pub span: Span,
    /// Where to insert `mut ` to make this binding mutable (param name / loop iterable).
    pub mut_fix: Option<Span>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtxKind {
    Init,
    Func,
    Lambda,
    Test,
    Goal,
    Const,
}

pub struct FnCtx {
    pub fid: FnId,
    pub ret: Type,
    pub kind: CtxKind,
    pub vars: HashMap<String, VarInfo>,
    pub nslots: u32,
    /// Declared type per slot (unresolved; `Unknown` for temporaries).
    pub slot_types: Vec<Type>,
    pub assigned: Vec<bool>,
    pub narrowed: Vec<Option<Type>>,
    pub loop_depth: u32,
    pub tparams: HashMap<String, u32>,
    pub module: usize,
    pub captures: Vec<(u32, CExpr)>,
    pub parent: Option<Box<FnCtx>>,
    pub globals_read: HashSet<String>,
    pub global_names: HashSet<String>,
    pub self_ty: Option<Type>,
}

impl FnCtx {
    pub fn new(fid: FnId, kind: CtxKind, module: usize, ret: Type) -> FnCtx {
        FnCtx {
            fid,
            ret,
            kind,
            vars: HashMap::new(),
            nslots: 0,
            slot_types: Vec::new(),
            assigned: Vec::new(),
            narrowed: Vec::new(),
            loop_depth: 0,
            tparams: HashMap::new(),
            module,
            captures: Vec::new(),
            parent: None,
            globals_read: HashSet::new(),
            global_names: HashSet::new(),
            self_ty: None,
        }
    }

    pub fn alloc_slot(&mut self) -> u32 {
        self.alloc_slot_ty(Type::Unknown)
    }

    /// A fresh slot that only ever holds values of type `ty`.
    pub fn alloc_slot_ty(&mut self, ty: Type) -> u32 {
        self.nslots += 1;
        self.slot_types.push(ty);
        self.nslots - 1
    }

    /// Find a variable here or in enclosing functions (creating by-value captures on the way).
    pub fn resolve(&mut self, name: &str) -> Option<VarInfo> {
        if let Some(v) = self.vars.get(name) {
            return Some(v.clone());
        }
        let parent = self.parent.as_mut()?;
        let pv = parent.resolve(name)?;
        if !parent.assigned.get(pv.idx).copied().unwrap_or(true) {
            return None;
        }
        let read = match pv.root {
            Root::Local(s) => CExpr::Local(s),
            Root::Global(g) => CExpr::Global(g),
        };
        let ty = parent.narrowed.get(pv.idx).cloned().flatten().unwrap_or_else(|| pv.ty.clone());
        let slot = self.alloc_slot_ty(ty.clone());
        self.captures.push((slot, read));
        let idx = self.assigned.len();
        self.assigned.push(true);
        self.narrowed.push(None);
        let info = VarInfo { root: Root::Local(slot), ty, kind: VarKind::Capture, idx, span: pv.span, mut_fix: None };
        self.vars.insert(name.to_string(), info.clone());
        Some(info)
    }
}

pub struct CheckOutput {
    pub program: Program,
    pub diags: Vec<Diag>,
    /// Inferred effects per function, after propagation.
    pub effects: Vec<u32>,
    pub sigs: Vec<FnSig>,
    /// Source file ids that hold goal implementations (model-written code) -> goal name.
    pub impl_files: HashMap<u16, String>,
    /// Index of the entry module (0 is the prelude).
    pub entry_module: usize,
}

pub struct Checker<'a> {
    pub sources: Sources,
    pub diags: Vec<Diag>,
    pub meta: Meta,
    pub fns: Vec<Function>,
    pub sigs: Vec<FnSig>,
    pub goals: Vec<GoalInfo>,
    pub goal_defs: Vec<Rc<ast::GoalDef>>,
    pub tests: Vec<TestInfo>,
    pub modules: Vec<ModuleInfo>,
    pub globals: Vec<GlobalInfo>,
    pub namespaces: HashMap<String, HashMap<String, FnId>>,
    pub builtin_methods: HashMap<(String, String), FnId>,
    pub class_defs: Vec<(Rc<ast::ClassDef>, usize)>,
    pub class_ids: HashMap<String, u32>,
    pub enum_defs: Vec<(Rc<ast::EnumDef>, usize)>,
    pub iface_defs: Vec<(Rc<ast::InterfaceDef>, usize)>,
    /// `class Circle(Shape):` — (class, interface, where it is written); checked once every signature is known.
    pub declared_ifaces: Vec<(u32, u32, Span)>,
    /// Every (is_enum, class or enum id, interface) pair some value was converted through; their effects are checked at the end.
    pub iface_uses: HashSet<(bool, u32, u32)>,
    /// Conformance checks in progress (an interface method may mention the interface itself).
    pub conform_stack: Vec<(Type, u32)>,
    /// Messages attached to UI elements (`ui.button("Add", Msg.Add)`), checked against the app's `update` at the end.
    pub ui_sinks: Vec<UiSink>,
    pub subst: Vec<Option<Type>>,
    pub f: FnCtx,
    pub fx_direct: Vec<u32>,
    pub callees: Vec<Vec<FnId>>,
    pub loader: &'a dyn Fn(&str) -> Option<String>,
    pub impls: &'a HashMap<String, String>,
    pub entry_module: usize,
    pub init_order: Vec<usize>,
    pub error_class: u32,
    pub page_class: u32,
    /// Names bound by `T = TypeVar("T")` (Python's older way to declare type parameters), per module.
    pub typevars: HashSet<(usize, String)>,
    /// Where a missing type parameter of the declaration being resolved would be declared.
    pub tparam_site: Option<TparamSite>,
    /// The same for the class or enum whose members are being resolved.
    pub owner_site: Option<TparamSite>,
    /// file ids of goal implementation sources (model-written code).
    pub impl_files: HashMap<u16, String>,
    /// Functions defined in goal implementations: (function, definition, module).
    pub impl_defs: Vec<(FnId, Rc<ast::FuncDef>, usize)>,
}

/// Type-check a program. `loader` maps a path to its source text (disk or an
/// embedded bundle). `impls` maps code-goal names to implementation source.
pub fn check_program(entry_path: &str, loader: &dyn Fn(&str) -> Option<String>, impls: &HashMap<String, String>) -> CheckOutput {
    let mut c = Checker {
        sources: Sources::default(),
        diags: Vec::new(),
        meta: Meta::default(),
        fns: Vec::new(),
        sigs: Vec::new(),
        goals: Vec::new(),
        goal_defs: Vec::new(),
        tests: Vec::new(),
        modules: Vec::new(),
        globals: Vec::new(),
        namespaces: HashMap::new(),
        builtin_methods: HashMap::new(),
        class_defs: Vec::new(),
        class_ids: HashMap::new(),
        enum_defs: Vec::new(),
        iface_defs: Vec::new(),
        declared_ifaces: Vec::new(),
        iface_uses: HashSet::new(),
        conform_stack: Vec::new(),
        ui_sinks: Vec::new(),
        subst: Vec::new(),
        f: FnCtx::new(0, CtxKind::Const, 0, Type::NoneT),
        fx_direct: Vec::new(),
        callees: Vec::new(),
        loader,
        impls,
        entry_module: 0,
        init_order: Vec::new(),
        error_class: 0,
        page_class: 0,
        typevars: HashSet::new(),
        tparam_site: None,
        owner_site: None,
        impl_files: HashMap::new(),
        impl_defs: Vec::new(),
    };
    c.run(entry_path);
    c.finish()
}

/// A message given to a `ui` builder: its (inferred) type, the argument and where it was written.
#[derive(Clone, Debug)]
pub struct UiSink {
    pub ty: Type,
    pub arg: ast::Expr,
    pub module: usize,
}

/// The place where a declaration lists its type parameters: after its name (`def first` -> `def first[T]`)
/// or inside the brackets that are already there.
#[derive(Clone, Debug)]
pub struct TparamSite {
    pub at: Span,
    pub has_brackets: bool,
    /// How the declaration would read with a parameter, for messages: `class Box[T]:`.
    pub shape: String,
}

impl TparamSite {
    fn new(keyword: &str, name: &ast::Ident, type_params: &[ast::Ident]) -> TparamSite {
        match type_params.last() {
            Some(last) => TparamSite { at: last.span.end(), has_brackets: true, shape: format!("{} {}[..., T]", keyword, name.name) },
            None => TparamSite { at: name.span.end(), has_brackets: false, shape: format!("{} {}[T]", keyword, name.name) },
        }
    }
}

/// `T = TypeVar("T")` and its relatives: Python's pre-3.12 declaration of a type parameter.
fn typevar_decl(s: &ast::Stmt) -> Option<&str> {
    let StmtKind::Assign { target, ty: None, value } = &s.kind else { return None };
    let (ExprKind::Name(name), ExprKind::Call { func, .. }) = (&target.kind, &value.kind) else { return None };
    match &func.kind {
        ExprKind::Name(f) if f == "TypeVar" || f == "ParamSpec" || f == "TypeVarTuple" => Some(name),
        ExprKind::Attr(_, f) if f.name == "TypeVar" => Some(name),
        _ => None,
    }
}

/// Does an undefined type name look like a type parameter (`T`, `K`, `T2`)?
fn tparam_like(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_uppercase()) && chars.all(|c| c.is_ascii_digit()) && name.len() <= 2
}

fn is_decl(kind: &StmtKind) -> bool {
    matches!(kind, StmtKind::FuncDef(_) | StmtKind::ClassDef(_) | StmtKind::EnumDef(_) | StmtKind::InterfaceDef(_) | StmtKind::GoalDef(_) | StmtKind::TestDef(_) | StmtKind::Import(_))
}

// ------------------------------------------------------------- AST scans

pub fn walk_expr(e: &ast::Expr, f: &mut dyn FnMut(&ast::Expr)) {
    f(e);
    match &e.kind {
        ExprKind::FStr(parts) => {
            for p in parts {
                if let ast::FPart::Expr { expr, .. } = p {
                    walk_expr(expr, f);
                }
            }
        }
        ExprKind::Attr(o, _) => walk_expr(o, f),
        ExprKind::Index(a, b) => {
            walk_expr(a, f);
            walk_expr(b, f);
        }
        ExprKind::Slice(a, b, c, d) => {
            walk_expr(a, f);
            for x in [b, c, d].into_iter().flatten() {
                walk_expr(x, f);
            }
        }
        ExprKind::Call { func, args } => {
            walk_expr(func, f);
            for a in args {
                walk_expr(&a.value, f);
            }
        }
        ExprKind::Unary(_, a) | ExprKind::Not(a) | ExprKind::Try(a) | ExprKind::Await(a) | ExprKind::Spawn(a) => walk_expr(a, f),
        ExprKind::Binary(_, a, b) | ExprKind::And(a, b) | ExprKind::Or(a, b) => {
            walk_expr(a, f);
            walk_expr(b, f);
        }
        ExprKind::Compare(a, rest) => {
            walk_expr(a, f);
            for (_, x) in rest {
                walk_expr(x, f);
            }
        }
        ExprKind::IfExp { cond, then, els } => {
            walk_expr(cond, f);
            walk_expr(then, f);
            walk_expr(els, f);
        }
        ExprKind::List(xs) | ExprKind::Tuple(xs) | ExprKind::Set(xs) => {
            for x in xs {
                walk_expr(x, f);
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                walk_expr(k, f);
                walk_expr(v, f);
            }
        }
        ExprKind::ListComp { elt, clauses } | ExprKind::SetComp { elt, clauses } => {
            walk_expr(elt, f);
            walk_clauses(clauses, f);
        }
        ExprKind::DictComp { key, value, clauses } => {
            walk_expr(key, f);
            walk_expr(value, f);
            walk_clauses(clauses, f);
        }
        ExprKind::Lambda { body, .. } => walk_expr(body, f),
        _ => {}
    }
}

fn walk_clauses(clauses: &[ast::CompClause], f: &mut dyn FnMut(&ast::Expr)) {
    for c in clauses {
        walk_expr(&c.target, f);
        walk_expr(&c.iter, f);
        for x in &c.conds {
            walk_expr(x, f);
        }
    }
}

/// Visit every expression in a statement list (deep, including nested defs).
pub fn walk_stmts(stmts: &[ast::Stmt], f: &mut dyn FnMut(&ast::Expr)) {
    for s in stmts {
        match &s.kind {
            StmtKind::Expr(e) | StmtKind::Del(e) => walk_expr(e, f),
            StmtKind::Assign { target, value, .. } | StmtKind::AugAssign { target, value, .. } => {
                walk_expr(target, f);
                walk_expr(value, f);
            }
            StmtKind::If { cond, then, els } => {
                walk_expr(cond, f);
                walk_stmts(then, f);
                walk_stmts(els, f);
            }
            StmtKind::While { cond, body } => {
                walk_expr(cond, f);
                walk_stmts(body, f);
            }
            StmtKind::For { target, iter, body, .. } => {
                walk_expr(target, f);
                walk_expr(iter, f);
                walk_stmts(body, f);
            }
            StmtKind::Return(Some(e)) => walk_expr(e, f),
            StmtKind::Assert { cond, msg } => {
                walk_expr(cond, f);
                if let Some(m) = msg {
                    walk_expr(m, f);
                }
            }
            StmtKind::Match { subject, arms } => {
                walk_expr(subject, f);
                for a in arms {
                    if let Some(g) = &a.guard {
                        walk_expr(g, f);
                    }
                    walk_stmts(&a.body, f);
                }
            }
            StmtKind::FuncDef(d) => walk_def(d, f),
            StmtKind::ClassDef(c) => {
                for m in &c.methods {
                    walk_def(m, f);
                }
                for fd in &c.fields {
                    if let Some(d) = &fd.default {
                        walk_expr(d, f);
                    }
                }
            }
            StmtKind::EnumDef(c) => {
                for m in &c.methods {
                    walk_def(m, f);
                }
            }
            StmtKind::InterfaceDef(c) => {
                for m in &c.methods {
                    walk_def(m, f);
                }
            }
            StmtKind::GoalDef(g) => {
                for (_, e) in &g.settings {
                    walk_expr(e, f);
                }
                for c in &g.checks {
                    walk_expr(&c.expr, f);
                    if let Some(m) = &c.msg {
                        walk_expr(m, f);
                    }
                }
            }
            StmtKind::TestDef(t) => walk_stmts(&t.body, f),
            _ => {}
        }
    }
}

fn walk_def(d: &ast::FuncDef, f: &mut dyn FnMut(&ast::Expr)) {
    for p in &d.params {
        if let Some(e) = &p.default {
            walk_expr(e, f);
        }
    }
    walk_stmts(&d.body, f);
}

fn target_names(t: &ast::Expr, out: &mut HashSet<String>) {
    match &t.kind {
        ExprKind::Name(n) => {
            out.insert(n.clone());
        }
        ExprKind::Tuple(xs) | ExprKind::List(xs) => {
            for x in xs {
                target_names(x, out);
            }
        }
        _ => {}
    }
}

/// Names assigned by these statements (not descending into nested defs).
pub fn assigned_names(stmts: &[ast::Stmt], out: &mut HashSet<String>) {
    for s in stmts {
        match &s.kind {
            StmtKind::Assign { target, .. } | StmtKind::AugAssign { target, .. } => target_names(target, out),
            StmtKind::If { then, els, .. } => {
                assigned_names(then, out);
                assigned_names(els, out);
            }
            StmtKind::While { body, .. } => assigned_names(body, out),
            StmtKind::For { target, body, .. } => {
                target_names(target, out);
                assigned_names(body, out);
            }
            StmtKind::Match { arms, .. } => {
                for a in arms {
                    assigned_names(&a.body, out);
                }
            }
            StmtKind::FuncDef(d) => {
                out.insert(d.name.name.clone());
            }
            _ => {}
        }
    }
}

fn contains_break(stmts: &[ast::Stmt]) -> bool {
    stmts.iter().any(|s| match &s.kind {
        StmtKind::Break => true,
        StmtKind::If { then, els, .. } => contains_break(then) || contains_break(els),
        StmtKind::Match { arms, .. } => arms.iter().any(|a| contains_break(&a.body)),
        _ => false,
    })
}

pub fn is_place_like(e: &ast::Expr) -> bool {
    match &e.kind {
        ExprKind::Name(_) => true,
        ExprKind::Attr(o, _) => is_place_like(o),
        ExprKind::Index(o, _) => is_place_like(o),
        _ => false,
    }
}

/// Hints for Python modules that do not exist in Iris.
fn foreign_module_hint(name: &str) -> &'static str {
    match name {
        "os" | "pathlib" | "shutil" | "glob" | "io" => "file access is in the built-in `fs` namespace: `fs.read(path)?`, `fs.write(path, text)?`, `fs.exists(path)`, `fs.list(dir)?`; environment in `env`",
        "sys" => "use `env.args()` for arguments, `eprint(...)` for stderr and `exit(code)` to stop",
        "requests" | "urllib" | "httpx" | "aiohttp" => "HTTP is built in: `http.get(url)?`, `http.post(url, body)?` return a `Response` with `.status`, `.body`, `.json()`",
        "subprocess" => "use `proc.run([\"cmd\", \"arg\"])?` which returns `ProcResult(code, stdout, stderr)`",
        "re" => "Iris has no regex module yet; use `str` methods (`split`, `find`, `startswith`, `isdigit`, slicing)",
        "datetime" => "use `time.now()` (seconds since the Unix epoch as a float)",
        "asyncio" | "threading" | "concurrent" | "multiprocessing" => "concurrency is built in: `t = spawn f(x)` starts a task, `await t` gets its result",
        "collections" | "itertools" | "functools" | "heapq" | "bisect" | "copy" | "string" | "operator" => "Iris has no such module; use the built-in `list`/`dict`/`set` types, comprehensions and plain loops (values are copied on assignment, so `copy` is never needed)",
        "numpy" | "pandas" | "np" | "pd" => "Iris has no third-party packages; use `list[float]` and loops",
        "logging" => "use `print(...)` / `eprint(...)`",
        "unittest" | "pytest" => "tests are built in: `test \"name\":` blocks with `assert`, run by `iris test`",
        "anthropic" | "openai" => "LLM calls are built in: declare a `goal` block, or call `llm.ask(prompt)?`",
        "selenium" | "playwright" => "browser automation is built in: `page = browser.open(url)?`, then `page.click(...)`, `page.fill(...)`; or declare a `goal` with a `Page` parameter",
        _ => "Iris programs are self-contained: import your own `.iris` files, everything else is in the built-in namespaces (math, json, fs, http, time, rand, env, proc, llm, browser)",
    }
}

const IGNORED_MODULES: &[&str] = &["typing", "dataclasses", "enum", "__future__", "abc", "typing_extensions"];

impl<'a> Checker<'a> {
    pub fn err(&mut self, code: &'static str, span: Span, msg: impl Into<String>) {
        self.diags.push(Diag::error(code, span, msg));
    }

    /// A type as the programmer would write it; generic parameters carry the names of the
    /// declaration being checked (`K`, `V`), not positional placeholders.
    pub fn show(&self, t: &Type) -> String {
        let t = self.resolve(t);
        if self.f.tparams.is_empty() {
            return t.show(&self.meta);
        }
        let n = self.f.tparams.values().map(|i| *i as usize + 1).max().unwrap_or(0);
        let mut names = vec![String::new(); n];
        for (name, i) in &self.f.tparams {
            names[*i as usize] = name.clone();
        }
        t.show_with(&self.meta, &names)
    }

    /// Bring type parameters into scope: first those of the enclosing class (`owner`, already
    /// validated where the class is declared), then the declaration's own.
    fn declare_tparams(&mut self, owner: &[ast::Ident], own: &[ast::Ident]) -> Vec<String> {
        const RESERVED: &[&str] = &["int", "float", "bool", "str", "list", "dict", "set", "tuple", "None", "Json", "Result", "Task", "Optional", "Option", "Callable", "Any", "fn"];
        let mut names = Vec::new();
        for (i, tp) in owner.iter().chain(own.iter()).enumerate() {
            let is_own = i >= owner.len();
            if RESERVED.contains(&tp.name.as_str()) {
                if is_own {
                    self.diags.push(
                        Diag::error("E0309", tp.span, format!("`{}` is a built-in type, so it cannot name a type parameter", tp.name))
                            .help("a type parameter is a placeholder you name yourself, usually one capital letter: `class Stack[T]:`, `def first[T](xs: list[T]) -> T:`"),
                    );
                }
            } else if self.f.tparams.contains_key(&tp.name) {
                if is_own {
                    let what = if owner.iter().any(|o| o.name == tp.name) { "is already a type parameter of the enclosing class" } else { "is declared twice" };
                    self.diags.push(Diag::error("E0208", tp.span, format!("type parameter `{}` {}", tp.name, what)).help("give it a different name, for example `U`"));
                }
            } else {
                self.f.tparams.insert(tp.name.clone(), i as u32);
            }
            names.push(tp.name.clone());
        }
        names
    }

    fn new_fn(&mut self, sig: FnSig) -> FnId {
        let id = self.fns.len() as FnId;
        self.fns.push(Function { name: sig.name.clone(), span: sig.span, ..Function::default() });
        self.sigs.push(sig);
        self.fx_direct.push(0);
        self.callees.push(Vec::new());
        id
    }

    fn blank_sig(&self, name: &str, module: usize, span: Span) -> FnSig {
        FnSig {
            name: name.to_string(),
            ntparams: 0,
            tparam_names: Vec::new(),
            params: Vec::new(),
            ret: Type::NoneT,
            declared_fx: 0,
            has_uses: false,
            uses_span: span,
            builtin: None,
            is_method: false,
            def: None,
            module,
            owner: Owner::None,
            span,
            is_root: false,
            has_ret: false,
            ret_span: span,
            is_abstract: false,
        }
    }

    // ------------------------------------------------------------ driver

    fn run(&mut self, entry_path: &str) {
        // Module 0: the prelude.
        self.load_module("<prelude>", "prelude", PRELUDE.to_string(), true);
        self.error_class = self.class_ids.get("Error").copied().unwrap_or(0);
        self.page_class = self.class_ids.get("Page").copied().unwrap_or(0);
        // Entry module (and, recursively, its imports).
        match (self.loader)(entry_path) {
            Some(text) => {
                let name = module_name_of(entry_path);
                let idx = self.load_module(entry_path, &name, text, false);
                self.entry_module = idx;
            }
            None => {
                let file = self.sources.add(entry_path, "");
                self.err("E0001", Span::new(file, 0, 0), format!("cannot read `{}`", entry_path));
                return;
            }
        }
        self.load_goal_impls();
        for m in 0..self.modules.len() {
            self.declare_types(m);
        }
        for m in 0..self.modules.len() {
            self.declare_sigs(m);
        }
        self.check_declared_ifaces();
        for (fid, d, m) in self.impl_defs.clone() {
            let sig = self.make_sig(&d, m, Owner::None, &[], d.name.name.clone());
            self.fns[fid as usize].doc = d.doc.clone();
            self.sigs[fid as usize] = sig;
        }
        self.declare_defaults();
        // Module initialisers first: they fix the types of module-level variables.
        let order = self.init_order.clone();
        for m in order {
            self.check_init(m);
        }
        // Function bodies.
        for fid in 0..self.sigs.len() {
            if self.sigs[fid].def.is_some() && self.sigs[fid].builtin.is_none() && !self.sigs[fid].is_root && !self.sigs[fid].is_abstract {
                self.check_function(fid as FnId);
            }
        }
        for m in 0..self.modules.len() {
            self.check_tests(m);
        }
        for gid in 0..self.goals.len() {
            self.check_goal(gid);
        }
        self.check_ui_messages();
        self.check_effects();
    }

    fn finish(mut self) -> CheckOutput {
        // Propagated effects.
        let effects = self.propagate_effects();
        for (i, f) in self.fns.iter_mut().enumerate() {
            f.effects = effects[i];
        }
        // Dispatch tables: which function a class (or enum) runs for each method of each interface.
        // Generics are erased, so the tables are per class id; whether a particular `Box[int]` may be
        // used as the interface at all was decided statically, where the value was converted.
        for i in 0..self.meta.ifaces.len() {
            let names: Vec<String> = self.meta.ifaces[i].methods.iter().map(|m| m.name.clone()).collect();
            let table = |methods: &HashMap<String, u32>| -> Option<Vec<u32>> { names.iter().map(|n| methods.get(n).copied()).collect() };
            let class_impls: Vec<Option<Vec<u32>>> = self.meta.classes.iter().map(|c| table(&c.methods)).collect();
            let enum_impls: Vec<Option<Vec<u32>>> = self.meta.enums.iter().map(|e| table(&e.methods)).collect();
            self.meta.ifaces[i].class_impls = class_impls;
            self.meta.ifaces[i].enum_impls = enum_impls;
        }
        let entry = self.entry_module;
        let main_fn = match self.modules.get(entry).and_then(|m| m.items.get("main")) {
            Some(Item::Fn(fid)) if self.sigs[*fid as usize].params.is_empty() => Some(*fid),
            _ => None,
        };
        let entry_has_code = self.modules.get(entry).map(|m| m.has_code).unwrap_or(false);
        let inits: Vec<FnId> = self.init_order.iter().map(|&m| self.modules[m].init_fn).collect();
        let const_inits: Vec<FnId> = self.init_order.iter().map(|&m| self.modules[m].const_init_fn).collect();
        // Stable ordering of diagnostics: by file, then position.
        self.diags.sort_by_key(|d| (d.span.file, d.span.lo));
        self.diags.dedup_by(|a, b| a.code == b.code && a.span == b.span && a.message == b.message);
        // Types recorded during checking may still mention inference variables
        // that were bound later; store them fully resolved.
        for i in 0..self.fns.len() {
            let slots: Vec<Type> = self.fns[i].slot_types.iter().map(|t| self.resolve(t)).collect();
            let params: Vec<Type> = self.fns[i].params.iter().map(|p| self.resolve(&p.ty)).collect();
            let ret = self.resolve(&self.fns[i].ret);
            let f = &mut self.fns[i];
            f.slot_types = slots;
            for (p, t) in f.params.iter_mut().zip(params) {
                p.ty = t;
            }
            f.ret = ret;
        }
        let global_types: Vec<Type> = self.globals.iter().map(|g| g.ty.as_ref().map(|t| self.resolve(t)).unwrap_or(Type::Unknown)).collect();
        let program = Program {
            fns: self.fns,
            meta: self.meta,
            goals: self.goals,
            tests: self.tests,
            global_names: self.globals.iter().map(|g| g.name.clone()).collect(),
            global_types,
            inits,
            const_inits,
            main_fn,
            entry_has_code,
            sources: self.sources,
            error_class: self.error_class,
            class_ids: self.class_ids,
        };
        CheckOutput { program, diags: self.diags, effects, sigs: self.sigs, impl_files: self.impl_files, entry_module: entry }
    }

    // ----------------------------------------------------------- modules

    fn load_module(&mut self, path: &str, name: &str, text: String, is_prelude: bool) -> usize {
        let file = self.sources.add(path, &text);
        let (module_ast, mut diags) = parse_module(&text, file, is_prelude);
        self.diags.append(&mut diags);
        let idx = self.modules.len();
        let mut init_sig = self.blank_sig(&format!("<module {}>", name), idx, Span::new(file, 0, 0));
        init_sig.is_root = true;
        init_sig.ret = Type::result(Type::NoneT);
        let init_fn = self.new_fn(init_sig.clone());
        init_sig.name = format!("<constants of {}>", name);
        let const_init_fn = self.new_fn(init_sig);
        self.modules.push(ModuleInfo { name: name.to_string(), path: path.to_string(), file, ast: Rc::new(module_ast), items: HashMap::new(), init_fn, const_init_fn, is_prelude, has_code: false });
        self.declare_names(idx);
        self.init_order.push(idx);
        idx
    }

    fn define(&mut self, m: usize, name: &str, item: Item, span: Span) {
        if self.modules[m].items.contains_key(name) {
            self.err("E0208", span, format!("`{}` is already defined in this module", name));
            return;
        }
        self.modules[m].items.insert(name.to_string(), item);
    }

    /// Pass A: register every top-level name, load imports.
    fn declare_names(&mut self, m: usize) {
        let module_ast = self.modules[m].ast.clone();
        let is_prelude = self.modules[m].is_prelude;
        let is_entry_candidate = !is_prelude && self.modules.len() == 2;
        for s in &module_ast.stmts {
            match &s.kind {
                StmtKind::Import(imp) => self.declare_import(m, imp),
                StmtKind::ClassDef(c) => {
                    if c.is_extern {
                        continue;
                    }
                    let id = self.meta.classes.len() as u32;
                    self.meta.classes.push(ClassInfo { name: c.name.name.clone(), tparams: c.type_params.iter().map(|t| t.name.clone()).collect(), doc: c.doc.clone(), ..ClassInfo::default() });
                    self.class_defs.push((c.clone(), m));
                    self.class_ids.insert(c.name.name.clone(), id);
                    self.define(m, &c.name.name, Item::Class(id), c.name.span);
                }
                StmtKind::InterfaceDef(i) => {
                    let id = self.meta.ifaces.len() as u32;
                    self.meta.ifaces.push(IfaceInfo { name: i.name.name.clone(), doc: i.doc.clone(), ..IfaceInfo::default() });
                    self.iface_defs.push((i.clone(), m));
                    self.define(m, &i.name.name, Item::Iface(id), i.name.span);
                }
                StmtKind::EnumDef(e) => {
                    let id = self.meta.enums.len() as u32;
                    self.meta.enums.push(EnumInfo { name: e.name.name.clone(), tparams: e.type_params.iter().map(|t| t.name.clone()).collect(), doc: e.doc.clone(), ..EnumInfo::default() });
                    self.enum_defs.push((e.clone(), m));
                    self.define(m, &e.name.name, Item::Enum(id), e.name.span);
                }
                StmtKind::FuncDef(d) => {
                    let mut sig = self.blank_sig(&d.name.name, m, d.name.span);
                    sig.def = Some(d.clone());
                    let fid = self.new_fn(sig);
                    if is_prelude && d.name.name.contains('.') {
                        let (ns, member) = d.name.name.split_once('.').unwrap();
                        self.namespaces.entry(ns.to_string()).or_default().insert(member.to_string(), fid);
                    } else {
                        self.define(m, &d.name.name, Item::Fn(fid), d.name.span);
                    }
                }
                StmtKind::GoalDef(g) => {
                    let gid = self.goals.len() as u32;
                    self.goals.push(GoalInfo {
                        name: g.name.name.clone(),
                        params: Vec::new(),
                        ret: Type::NoneT,
                        doc: g.doc.clone().unwrap_or_default(),
                        src: g.src.clone(),
                        mode: GoalMode::Value,
                        settings: Vec::new(),
                        checks: Vec::new(),
                        nslots: 0,
                        result_slot: 0,
                        impl_fn: None,
                        allowed_effects: 0,
                        span: g.span,
                        module: m,
                    });
                    self.goal_defs.push(g.clone());
                    self.define(m, &g.name.name, Item::Goal(gid), g.name.span);
                }
                _ => {}
            }
        }
        // Module-level variables.
        let mut assigned = HashSet::new();
        let top: Vec<ast::Stmt> = module_ast.stmts.iter().filter(|s| !is_decl(&s.kind) && typevar_decl(s).is_none()).cloned().collect();
        for s in &module_ast.stmts {
            if let Some(name) = typevar_decl(s) {
                if !self.modules[m].items.contains_key("TypeVar") {
                    self.typevars.insert((m, name.to_string()));
                }
            }
        }
        assigned_names(&top, &mut assigned);
        let mut global_names: Vec<String> = if is_entry_candidate {
            // Entry module: only variables mentioned inside functions need global storage.
            let mut mentioned = HashSet::new();
            let decls: Vec<ast::Stmt> = module_ast.stmts.iter().filter(|s| is_decl(&s.kind)).cloned().collect();
            walk_stmts(&decls, &mut |e| {
                if let ExprKind::Name(n) = &e.kind {
                    mentioned.insert(n.clone());
                }
            });
            assigned.into_iter().filter(|n| mentioned.contains(n)).collect()
        } else {
            assigned.into_iter().collect()
        };
        global_names.sort();
        for name in global_names {
            if name == "_" || self.modules[m].items.contains_key(&name) {
                continue;
            }
            let gid = self.globals.len() as u32;
            self.globals.push(GlobalInfo { name: name.clone(), ty: None, module: m });
            self.modules[m].items.insert(name, Item::Global(gid));
        }
        let has_code = module_ast.stmts.iter().any(|s| match &s.kind {
            k if is_decl(k) => false,
            StmtKind::Pass | StmtKind::Error => false,
            StmtKind::Expr(e) => !matches!(e.kind, ExprKind::Str(_) | ExprKind::Ellipsis),
            StmtKind::Assign { target, .. } => !matches!(target.kind, ExprKind::Name(_)),
            _ => true,
        });
        self.modules[m].has_code = has_code;
    }

    fn declare_import(&mut self, m: usize, imp: &ast::ImportDef) {
        let first = imp.module[0].name.clone();
        let dotted: Vec<String> = imp.module.iter().map(|i| i.name.clone()).collect();
        // Built-in namespaces need no import; accept it silently.
        if NAMESPACES.contains(&first.as_str()) || first == "random" || IGNORED_MODULES.contains(&first.as_str()) {
            return;
        }
        // Resolve relative to the importing file's directory.
        let base = self.modules[m].path.replace('\\', "/");
        let dir = match base.rfind('/') {
            Some(i) => base[..i + 1].to_string(),
            None => String::new(),
        };
        let rel = format!("{}{}.iris", dir, dotted.join("/"));
        let existing = self.modules.iter().position(|mi| mi.path.replace('\\', "/") == rel);
        let target = match existing {
            Some(i) => Some(i),
            None => match (self.loader)(&rel) {
                Some(text) => Some(self.load_module(&rel, dotted.last().unwrap(), text, false)),
                None => None,
            },
        };
        let Some(target) = target else {
            self.diags.push(Diag::error("E0204", imp.span, format!("no module named `{}`", dotted.join("."))).help(foreign_module_hint(&first)));
            // Bind the names anyway so later uses do not cascade.
            return;
        };
        if imp.is_from {
            for (name, alias) in &imp.names {
                match self.modules[target].items.get(&name.name).cloned() {
                    Some(item) => {
                        let local = alias.as_ref().unwrap_or(name);
                        self.define(m, &local.name, item, local.span);
                    }
                    None => {
                        let names: Vec<String> = self.modules[target].items.keys().cloned().collect();
                        let mut d = Diag::error("E0204", name.span, format!("module `{}` has no `{}`", dotted.join("."), name.name));
                        if let Some(s) = closest(&name.name, names.iter().map(|s| s.as_str())) {
                            d = d.fix(format!("did you mean `{}`?", s), name.span, s, false);
                        }
                        self.diags.push(d);
                    }
                }
            }
        } else {
            let local = imp.alias.clone().unwrap_or_else(|| imp.module.last().unwrap().clone());
            self.define(m, &local.name, Item::Module(target), local.span);
        }
    }

    /// Goal implementations (model-written code) are parsed as extra top-level
    /// functions of the module that declares the goal.
    fn load_goal_impls(&mut self) {
        // Sorted: function and file ids must not depend on hash-map order
        // (ahead-of-time compiled code refers to them).
        let mut impls: Vec<(String, String)> = self.impls.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        impls.sort();
        for (goal_name, text) in impls {
            let Some(gid) = self.goals.iter().position(|g| g.name == goal_name) else { continue };
            let m = self.goals[gid].module;
            let path = format!("<impl {}>", goal_name);
            let file = self.sources.add(&path, &text);
            self.impl_files.insert(file, goal_name.clone());
            let (module_ast, mut diags) = parse_module(&text, file, false);
            self.diags.append(&mut diags);
            let mut found = false;
            for s in &module_ast.stmts {
                match &s.kind {
                    StmtKind::FuncDef(d) => {
                        let mut sig = self.blank_sig(&d.name.name, m, d.name.span);
                        sig.def = Some(d.clone());
                        let fid = self.new_fn(sig);
                        self.impl_defs.push((fid, d.clone(), m));
                        if d.name.name == goal_name {
                            self.goals[gid].impl_fn = Some(fid);
                            found = true;
                        } else {
                            self.define(m, &d.name.name, Item::Fn(fid), d.name.span);
                        }
                    }
                    StmtKind::Import(_) | StmtKind::Pass | StmtKind::Error => {}
                    StmtKind::Expr(e) if matches!(e.kind, ExprKind::Str(_)) => {}
                    _ => {
                        self.diags.push(
                            Diag::error("E0605", s.span, "a goal implementation may only contain function definitions")
                                .help(format!("define `def {}(...)` and optional helper functions; no top-level statements", goal_name)),
                        );
                    }
                }
            }
            if !found {
                self.diags.push(
                    Diag::error("E0604", Span::new(file, 0, 0), format!("the implementation must define a function named `{}`", goal_name))
                        .help(format!("write `def {}(...)` with exactly the goal's parameters and return type", goal_name)),
                );
            }
        }
    }

    pub fn lookup_item(&self, name: &str) -> Option<Item> {
        if let Some(it) = self.modules[self.f.module].items.get(name) {
            return Some(it.clone());
        }
        if let Some(it) = self.modules[0].items.get(name) {
            return Some(it.clone());
        }
        if NAMESPACES.contains(&name) {
            return Some(Item::Namespace(name.to_string()));
        }
        if name == "random" {
            return Some(Item::Namespace("rand".to_string()));
        }
        None
    }

    // -------------------------------------------------------------- types

    pub fn resolve_type(&mut self, t: &ast::TypeExpr) -> Type {
        match &t.kind {
            ast::TypeKind::None => Type::NoneT,
            ast::TypeKind::Optional(inner) => Type::option(self.resolve_type(inner)),
            ast::TypeKind::Tuple(items) => Type::tuple(items.iter().map(|x| self.resolve_type(x)).collect()),
            ast::TypeKind::Fn(params, ret) => {
                let ps = params.iter().map(|x| self.resolve_type(x)).collect();
                let r = self.resolve_type(ret);
                Type::func(ps, r)
            }
            ast::TypeKind::Name(name, args) => self.resolve_named_type(name, args, t.span),
        }
    }

    fn resolve_named_type(&mut self, name: &str, args: &[ast::TypeExpr], span: Span) -> Type {
        let arity = |c: &mut Checker, n: usize, canonical: &str| -> bool {
            if args.len() != n {
                let shape = match canonical {
                    "dict" => "dict[K, V]",
                    "list" => "list[T]",
                    "set" => "set[T]",
                    "Result" => "Result[T]",
                    "Task" => "Task[T]",
                    _ => "T?",
                };
                c.diags.push(Diag::error("E0307", span, format!("`{}` takes {} type argument{}: write `{}`", name, n, if n == 1 { "" } else { "s" }, shape)));
                false
            } else {
                true
            }
        };
        match name {
            "int" | "Int" | "i64" | "i32" | "integer" | "long" => return Type::Int,
            "float" | "Float" | "f64" | "f32" | "double" | "number" => return Type::Float,
            "bool" | "Bool" | "boolean" => return Type::Bool,
            "str" | "Str" | "string" | "String" => return Type::Str,
            "None" | "NoneType" | "void" => return Type::NoneT,
            "Json" | "JSON" => return Type::Json,
            "Any" | "object" => {
                self.diags.push(
                    Diag::error("E0306", span, format!("Iris has no `{}` type", name)).help("use a concrete type; for dynamic JSON-like data use `Json`"),
                );
                return Type::Unknown;
            }
            "list" | "List" | "Sequence" | "Iterable" | "Iterator" | "Array" => {
                if !arity(self, 1, "list") {
                    return Type::Unknown;
                }
                return Type::list(self.resolve_type(&args[0]));
            }
            "set" | "Set" | "frozenset" => {
                if !arity(self, 1, "set") {
                    return Type::Unknown;
                }
                return Type::set(self.resolve_type(&args[0]));
            }
            "dict" | "Dict" | "Mapping" | "Map" => {
                if !arity(self, 2, "dict") {
                    return Type::Unknown;
                }
                let k = self.resolve_type(&args[0]);
                let v = self.resolve_type(&args[1]);
                return Type::dict(k, v);
            }
            "tuple" | "Tuple" => {
                return Type::tuple(args.iter().map(|x| self.resolve_type(x)).collect());
            }
            "Optional" | "Option" => {
                if !arity(self, 1, "Option") {
                    return Type::Unknown;
                }
                return Type::option(self.resolve_type(&args[0]));
            }
            "Result" => {
                if args.len() == 2 {
                    let second = args[1].span;
                    let first = args[0].span;
                    self.diags.push(
                        Diag::error("E0307", second, "`Result` takes one type argument; the error type is always `Error`").fix(
                            "remove the error type",
                            Span::new(span.file, first.hi, second.hi),
                            "",
                            true,
                        ),
                    );
                    return Type::result(self.resolve_type(&args[0]));
                }
                if !arity(self, 1, "Result") {
                    return Type::Unknown;
                }
                return Type::result(self.resolve_type(&args[0]));
            }
            "Task" => {
                if !arity(self, 1, "Task") {
                    return Type::Unknown;
                }
                return Type::task(self.resolve_type(&args[0]));
            }
            "Callable" => {
                if args.len() == 2 {
                    if let ast::TypeKind::Tuple(ps) = &args[0].kind {
                        let params = ps.iter().map(|x| self.resolve_type(x)).collect();
                        let ret = self.resolve_type(&args[1]);
                        return Type::func(params, ret);
                    }
                }
                self.diags.push(Diag::error("E0307", span, "write function types as `fn(A, B) -> R`"));
                return Type::Unknown;
            }
            _ => {}
        }
        if let Some(&i) = self.f.tparams.get(name) {
            return Type::Param(i);
        }
        // `module.Type`
        let item = if let Some((modname, member)) = name.split_once('.') {
            match self.lookup_item(modname) {
                Some(Item::Module(mi)) => self.modules[mi].items.get(member).cloned(),
                _ => None,
            }
        } else {
            self.lookup_item(name)
        };
        let (is_enum, id, tparams) = match item {
            Some(Item::Iface(id)) => {
                if !args.is_empty() {
                    self.diags.push(
                        Diag::error("E0309", span, format!("interface `{}` does not take type arguments", name))
                            .fix("remove the type arguments", Span::new(span.file, (span.lo + name.len() as u32).min(span.hi), span.hi), "", false),
                    );
                }
                return Type::Iface(id);
            }
            Some(Item::Class(id)) => (false, id, self.meta.classes[id as usize].tparams.clone()),
            Some(Item::Enum(id)) => (true, id, self.meta.enums[id as usize].tparams.clone()),
            _ => {
                let mut candidates: Vec<String> = self.modules[self.f.module].items.iter().filter(|(_, it)| matches!(it, Item::Class(_) | Item::Enum(_))).map(|(k, _)| k.clone()).collect();
                candidates.extend(["int", "float", "bool", "str", "list", "dict", "set", "tuple", "Result", "Json", "Error", "Page"].iter().map(|s| s.to_string()));
                let mut d = Diag::error("E0203", span, format!("unknown type `{}`", name));
                // An undeclared type parameter: `def first(xs: list[T]) -> T:` needs `def first[T](...)`.
                let declared_python_style = self.typevars.contains(&(self.f.module, name.to_string()));
                if declared_python_style || tparam_like(name) {
                    match self.tparam_site.clone() {
                        Some(site) => {
                            let text = if site.has_brackets { format!(", {}", name) } else { format!("[{}]", name) };
                            d = d.help(format!("`{}` is a type parameter: declare it in brackets after the name, `{}`", name, site.shape.replace("T]", &format!("{}]", name))));
                            d = d.fix(format!("declare the type parameter `{}`", name), site.at, text, true);
                        }
                        None => d = d.help(format!("to use `{}` as a type parameter, declare it on the enclosing function or class: `def f[{}](...)`, `class C[{}]:`", name, name, name)),
                    }
                } else if let Some(s) = closest(name, candidates.iter().map(|s| s.as_str())) {
                    d = d.fix(format!("did you mean `{}`?", s), span, s, false);
                }
                self.diags.push(d);
                return Type::Unknown;
            }
        };
        if args.len() != tparams.len() {
            let written = Span::new(span.file, span.lo, (span.lo + name.len() as u32).min(span.hi));
            if tparams.is_empty() {
                // `Point[int]` for a class that is not generic.
                self.diags.push(
                    Diag::error("E0309", span, format!("`{}` does not take type arguments", name))
                        .help(format!("`{}` is not generic; to make it generic declare its type parameters: `class {}[T]:`", name, name))
                        .fix("remove the type arguments", Span::new(span.file, written.hi, span.hi), "", false),
                );
                return if is_enum { Type::enumeration(id) } else { Type::class(id) };
            }
            let params = tparams.join(", ");
            let example = vec!["int"; tparams.len()].join(", ");
            let mut d = Diag::error(
                "E0309",
                span,
                format!("`{}` is generic and takes {} type argument{}: write `{}[{}]`", name, tparams.len(), if tparams.len() == 1 { "" } else { "s" }, name, params),
            );
            // Inside the class itself the arguments are its own parameters: `Stack` means `Stack[T]`.
            let own = match &self.f.self_ty {
                Some(Type::Class(sid, _)) => !is_enum && *sid == id,
                Some(Type::Enum(sid, _)) => is_enum && *sid == id,
                _ => false,
            };
            if args.is_empty() && own {
                d = d.fix(format!("write `{}[{}]`", name, params), written.end(), format!("[{}]", params), true);
            } else {
                d = d.help(format!("say what it holds, as with `list[int]`: for example `{}[{}]`", name, example));
            }
            self.diags.push(d);
            for a in args {
                let _ = self.resolve_type(a);
            }
            return Type::Unknown;
        }
        let targs: Vec<Type> = args.iter().map(|a| self.resolve_type(a)).collect();
        if is_enum {
            Type::Enum(id, std::sync::Arc::new(targs))
        } else {
            Type::Class(id, std::sync::Arc::new(targs))
        }
    }

    // --------------------------------------------------------- inference

    pub fn fresh(&mut self) -> Type {
        self.subst.push(None);
        Type::Var(self.subst.len() as u32 - 1)
    }

    /// Follow variable bindings at the top level.
    pub fn prune(&self, t: &Type) -> Type {
        let mut cur = t.clone();
        loop {
            match &cur {
                Type::Var(v) => match self.subst.get(*v as usize).and_then(|x| x.clone()) {
                    Some(next) => cur = next,
                    None => return cur,
                },
                _ => return cur,
            }
        }
    }

    /// Substitute all bound variables, deeply.
    pub fn resolve(&self, t: &Type) -> Type {
        let t = self.prune(t);
        match &t {
            Type::List(x) => Type::list(self.resolve(x)),
            Type::Set(x) => Type::set(self.resolve(x)),
            Type::Option(x) => Type::option(self.resolve(x)),
            Type::Result(x) => Type::result(self.resolve(x)),
            Type::Task(x) => Type::task(self.resolve(x)),
            Type::Dict(k, v) => Type::dict(self.resolve(k), self.resolve(v)),
            Type::Tuple(xs) => Type::tuple(xs.iter().map(|x| self.resolve(x)).collect()),
            Type::Fn(ps, r) => Type::func(ps.iter().map(|x| self.resolve(x)).collect(), self.resolve(r)),
            Type::Class(id, args) if !args.is_empty() => Type::Class(*id, std::sync::Arc::new(args.iter().map(|x| self.resolve(x)).collect())),
            Type::Enum(id, args) if !args.is_empty() => Type::Enum(*id, std::sync::Arc::new(args.iter().map(|x| self.resolve(x)).collect())),
            _ => t,
        }
    }

    /// Does inference variable `v` occur inside `t`? Binding it to such a type would be circular
    /// (`xs = []` then `xs.append(xs)`).
    fn occurs(&self, v: u32, t: &Type) -> bool {
        match self.prune(t) {
            Type::Var(x) => x == v,
            Type::List(x) | Type::Set(x) | Type::Option(x) | Type::Result(x) | Type::Task(x) => self.occurs(v, &x),
            Type::Dict(k, val) => self.occurs(v, &k) || self.occurs(v, &val),
            Type::Tuple(xs) => xs.iter().any(|x| self.occurs(v, x)),
            Type::Fn(ps, r) => ps.iter().any(|x| self.occurs(v, x)) || self.occurs(v, &r),
            Type::Class(_, args) | Type::Enum(_, args) => args.iter().any(|x| self.occurs(v, x)),
            _ => false,
        }
    }

    pub fn unify(&mut self, a: &Type, b: &Type) -> bool {
        let a = self.prune(a);
        let b = self.prune(b);
        match (&a, &b) {
            (Type::Unknown, _) | (_, Type::Unknown) | (Type::Never, _) | (_, Type::Never) => true,
            (Type::Var(x), Type::Var(y)) if x == y => true,
            (Type::Var(x), _) => {
                if self.occurs(*x, &b) {
                    return false;
                }
                self.subst[*x as usize] = Some(b.clone());
                true
            }
            (_, Type::Var(y)) => {
                if self.occurs(*y, &a) {
                    return false;
                }
                self.subst[*y as usize] = Some(a.clone());
                true
            }
            (Type::Class(x, xs), Type::Class(y, ys)) | (Type::Enum(x, xs), Type::Enum(y, ys)) => x == y && xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(p, q)| self.unify(p, q)),
            (Type::List(x), Type::List(y)) | (Type::Set(x), Type::Set(y)) | (Type::Option(x), Type::Option(y)) | (Type::Result(x), Type::Result(y)) | (Type::Task(x), Type::Task(y)) => {
                self.unify(x, y)
            }
            (Type::Dict(k1, v1), Type::Dict(k2, v2)) => self.unify(k1, k2) && self.unify(v1, v2),
            (Type::Tuple(xs), Type::Tuple(ys)) => xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| self.unify(x, y)),
            (Type::Fn(p1, r1), Type::Fn(p2, r2)) => p1.len() == p2.len() && p1.iter().zip(p2.iter()).all(|(x, y)| self.unify(x, y)) && self.unify(r1, r2),
            _ => a == b,
        }
    }

    /// Replace the generic parameters of a signature with the given types (fresh inference
    /// variables at a call, the receiver's type arguments at a field access).
    pub fn instantiate(&mut self, t: &Type, vars: &[Type]) -> Type {
        t.subst(vars)
    }

    pub fn json_compatible(&self, t: &Type) -> bool {
        match self.prune(t) {
            Type::Int | Type::Float | Type::Bool | Type::Str | Type::NoneT | Type::Json => true,
            Type::List(x) | Type::Option(x) => self.json_compatible(&x),
            Type::Dict(k, v) => matches!(self.prune(&k), Type::Str) && self.json_compatible(&v),
            _ => false,
        }
    }

    fn to_float(ce: CExpr) -> CExpr {
        match ce {
            CExpr::Const(Value::Int(i)) => CExpr::Const(Value::Float(i as f64)),
            other => CExpr::ToFloat(Box::new(other)),
        }
    }

    /// Convert an expression of type `from` to type `to`, inserting implicit
    /// conversions (int->float, T->T?, T->Result[T]). `Err` returns the
    /// expression unchanged when no conversion exists.
    pub fn try_coerce(&mut self, ce: CExpr, from: &Type, to: &Type) -> Result<CExpr, CExpr> {
        let from = self.prune(from);
        let to = self.prune(to);
        match (&from, &to) {
            (Type::Unknown, _) | (_, Type::Unknown) | (Type::Never, _) => return Ok(ce),
            (Type::Int, Type::Float) => return Ok(Self::to_float(ce)),
            (Type::NoneT, Type::Option(_)) => return Ok(ce),
            (f, Type::Option(inner)) if !matches!(f, Type::Option(_) | Type::Var(_)) => {
                let inner = (**inner).clone();
                return self.try_coerce(ce, &from, &inner);
            }
            (f, Type::Result(inner)) if !matches!(f, Type::Result(_) | Type::Var(_)) => {
                let inner = (**inner).clone();
                return self.try_coerce(ce, &from, &inner).map(|c| CExpr::MkOk(Box::new(c)));
            }
            (f, Type::Json) if !matches!(f, Type::Var(_)) && self.json_compatible(&from) => return Ok(ce),
            _ => {}
        }
        // Where an interface is expected, a class or enum that provides it converts without any
        // run-time step (the value is the same object) — also inside collections.
        if !self.meta.ifaces.is_empty() && (self.resolve(&to).has_iface() || self.resolve(&from).has_iface()) {
            return if self.is_subtype(&from, &to) { Ok(ce) } else { Err(ce) };
        }
        if self.unify(&from, &to) {
            Ok(ce)
        } else {
            Err(ce)
        }
    }

    /// Can a value of type `from` be used unchanged where `to` is expected? True for equal types
    /// and for a class or enum where an interface it provides is expected — also element-wise:
    /// arguments are copies, so a `list[Circle]` is safely a `list[Shape]`.
    pub fn is_subtype(&mut self, from: &Type, to: &Type) -> bool {
        let f = self.prune(from);
        let t = self.prune(to);
        match (&f, &t) {
            (Type::Class(id, _), Type::Iface(iid)) | (Type::Enum(id, _), Type::Iface(iid)) => {
                if self.conforms(&f, *iid).is_err() {
                    return false;
                }
                self.iface_uses.insert((matches!(f, Type::Enum(..)), *id, *iid));
                true
            }
            (Type::List(a), Type::List(b)) | (Type::Set(a), Type::Set(b)) | (Type::Option(a), Type::Option(b)) | (Type::Result(a), Type::Result(b)) | (Type::Task(a), Type::Task(b)) => self.is_subtype(a, b),
            (Type::Dict(k1, v1), Type::Dict(k2, v2)) => self.unify(k1, k2) && self.is_subtype(v1, v2),
            (Type::Tuple(xs), Type::Tuple(ys)) => xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| self.is_subtype(x, y)),
            // A function that accepts any `Shape` can stand in for one that is only ever given circles.
            (Type::Fn(p1, r1), Type::Fn(p2, r2)) => p1.len() == p2.len() && p2.iter().zip(p1.iter()).all(|(x, y)| self.is_subtype(x, y)) && self.is_subtype(r1, r2),
            _ => self.unify(&f, &t),
        }
    }

    /// A method signature as source text: `def area(self, scale: float) -> float`.
    fn sig_text(&self, sig: &FnSig, targs: &[Type]) -> String {
        let name = sig.name.rsplit('.').next().unwrap_or(&sig.name).to_string();
        let params: Vec<String> = sig
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let m = if p.is_mut { "mut " } else { "" };
                if i == 0 && sig.is_method {
                    format!("{}self", m)
                } else {
                    format!("{}{}: {}", m, p.name, self.show(&p.ty.subst(targs)))
                }
            })
            .collect();
        let ret = self.resolve(&sig.ret.subst(targs));
        let fx = if sig.declared_fx == 0 { String::new() } else { format!(" uses {}", effect_list(sig.declared_fx).join(", ")) };
        match ret {
            Type::NoneT => format!("def {}({}){}", name, params.join(", "), fx),
            other => format!("def {}({}) -> {}{}", name, params.join(", "), self.show(&other), fx),
        }
    }

    /// The functions with which a class or enum type provides interface `iid` (in the order of
    /// the interface's methods), or the reason it does not provide it.
    pub fn conforms(&mut self, from: &Type, iid: u32) -> Result<Vec<FnId>, String> {
        let from = self.resolve(from);
        let (owner, methods, targs, ntparams): (String, HashMap<String, u32>, Vec<Type>, usize) = match &from {
            Type::Class(cid, targs) => {
                let c = &self.meta.classes[*cid as usize];
                (c.name.clone(), c.methods.clone(), targs.to_vec(), c.tparams.len())
            }
            Type::Enum(eid, targs) => {
                let e = &self.meta.enums[*eid as usize];
                (e.name.clone(), e.methods.clone(), targs.to_vec(), e.tparams.len())
            }
            other => return Err(format!("a `{}` has no methods of its own; only classes and enums provide interfaces", self.show(other))),
        };
        let iface = self.meta.ifaces[iid as usize].clone();
        // `def scaled(self) -> Shape` in a class that is itself checked against `Shape`: assume it holds.
        if self.conform_stack.iter().any(|(t, i)| *i == iid && *t == from) {
            return Ok(iface.methods.iter().filter_map(|m| methods.get(&m.name).copied()).collect());
        }
        self.conform_stack.push((from.clone(), iid));
        let mut result = Ok(Vec::new());
        for m in &iface.methods {
            let want = self.sigs[m.func as usize].clone();
            let want_text = self.sig_text(&want, &[]);
            let Some(&fid) = methods.get(&m.name) else {
                result = Err(format!("`{}` has no method `{}`; `{}` requires `{}`", owner, m.name, iface.name, want_text));
                break;
            };
            let have = self.sigs[fid as usize].clone();
            let have_text = self.sig_text(&have, &targs);
            let differs = |why: String| format!("`{}.{}` is `{}`, but `{}` requires `{}` ({})", owner, m.name, have_text, iface.name, want_text, why);
            let mut problem: Option<String> = None;
            if !have.is_method || want.params.is_empty() {
                problem = Some(differs("it does not take `self`".to_string()));
            } else if have.ntparams as usize != ntparams {
                problem = Some(differs("a method with type parameters of its own cannot provide an interface method".to_string()));
            } else if have.params.len() != want.params.len() {
                problem = Some(differs("the number of parameters differs".to_string()));
            } else if have.params[0].is_mut && !want.params[0].is_mut {
                problem = Some(format!(
                    "`{}.{}` takes `mut self` (it changes the object), but `{}.{}` declares plain `self`; write `def {}(mut self, ...)` in the interface",
                    owner, m.name, iface.name, m.name, m.name
                ));
            } else {
                for k in 1..want.params.len() {
                    let (h, w) = (&have.params[k], &want.params[k]);
                    let hty = h.ty.subst(&targs);
                    if h.is_mut != w.is_mut {
                        problem = Some(differs(format!("parameter `{}` is `mut` in one and not in the other", w.name)));
                    } else if !self.is_subtype(&w.ty, &hty) {
                        problem = Some(differs(format!("the type of parameter `{}` differs", w.name)));
                    }
                    if problem.is_some() {
                        break;
                    }
                }
                if problem.is_none() && !self.is_subtype(&have.ret.subst(&targs), &want.ret) {
                    problem = Some(differs("the return type differs".to_string()));
                }
            }
            match (problem, &mut result) {
                (Some(p), _) => {
                    result = Err(p);
                    break;
                }
                (None, Ok(fns)) => fns.push(fid),
                (None, Err(_)) => {}
            }
        }
        self.conform_stack.pop();
        result
    }

    /// Why `from` cannot be used as `to` when the obstacle is an interface the class does not provide.
    fn iface_reason(&mut self, from: &Type, to: &Type) -> Option<String> {
        match (from, to) {
            (Type::Class(..) | Type::Enum(..), Type::Iface(iid)) => self.conforms(from, *iid).err(),
            (Type::List(a), Type::List(b)) | (Type::Set(a), Type::Set(b)) | (Type::Option(a), Type::Option(b)) | (Type::Result(a), Type::Result(b)) | (Type::Task(a), Type::Task(b)) => self.iface_reason(a, b),
            (Type::Dict(_, a), Type::Dict(_, b)) => self.iface_reason(a, b),
            (Type::Tuple(xs), Type::Tuple(ys)) if xs.len() == ys.len() => xs.iter().zip(ys.iter()).find_map(|(x, y)| self.iface_reason(x, y)),
            (f, Type::Option(b)) | (f, Type::Result(b)) if !matches!(f, Type::Option(_) | Type::Result(_)) => self.iface_reason(f, b),
            _ => None,
        }
    }

    /// `class Circle(Shape):` — the class says it provides the interface; hold it to that.
    fn check_declared_ifaces(&mut self) {
        for (cid, iid, span) in self.declared_ifaces.clone() {
            let n = self.meta.classes[cid as usize].tparams.len() as u32;
            let ty = Type::Class(cid, std::sync::Arc::new((0..n).map(Type::Param).collect()));
            match self.conforms(&ty, iid) {
                Ok(_) => {
                    self.iface_uses.insert((false, cid, iid));
                }
                Err(reason) => {
                    let (cname, iname) = (self.meta.classes[cid as usize].name.clone(), self.meta.ifaces[iid as usize].name.clone());
                    self.diags.push(Diag::error("E0350", span, format!("`{}` is declared as a `{}` but does not provide it", cname, iname)).help(reason));
                }
            }
        }
    }

    pub fn coerce(&mut self, ce: CExpr, from: &Type, to: &Type, span: Span, what: &str) -> CExpr {
        match self.try_coerce(ce, from, to) {
            Ok(c) => c,
            Err(c) => {
                self.mismatch(span, from, to, what);
                c
            }
        }
    }

    pub fn in_result_fn(&self) -> bool {
        matches!(self.prune(&self.f.ret), Type::Result(_)) && self.f.kind != CtxKind::Lambda
    }

    pub fn mismatch(&mut self, span: Span, from: &Type, to: &Type, what: &str) {
        let from = self.resolve(from);
        let to = self.resolve(to);
        if matches!(from, Type::Unknown) || matches!(to, Type::Unknown) {
            return;
        }
        // A class where an interface is expected: say exactly which method is missing or different.
        if to.has_iface() {
            if let Some(reason) = self.iface_reason(&from, &to) {
                let headline = match (&from, &to) {
                    (Type::Class(..) | Type::Enum(..), Type::Iface(_)) => format!("{}: `{}` does not provide interface `{}`", what, self.show(&from), self.show(&to)),
                    _ => format!("{}: expected `{}`, found `{}`", what, self.show(&to), self.show(&from)),
                };
                self.diags.push(Diag::error("E0350", span, headline).help(reason));
                return;
            }
        }
        let mut d = Diag::error("E0301", span, format!("{}: expected `{}`, found `{}`", what, self.show(&to), self.show(&from)));
        // `xs.append(xs)`: the element type would have to contain itself.
        let circular = match (&from, &to) {
            (Type::Var(v), other) | (other, Type::Var(v)) => !matches!(other, Type::Var(_)) && self.occurs(*v, other),
            _ => false,
        };
        if circular {
            d = d.help("this would put a collection inside itself, so its element type cannot be worked out; annotate the collection where it is created (for example `xs: list[list[int]] = []`)");
        }
        match (&from, &to) {
            (Type::Result(inner), t) if self.types_compatible(inner, t) => {
                if self.in_result_fn() {
                    d = d.help("this value is a `Result` (the call can fail); `?` propagates the error to the caller").fix("add `?`", span.end(), "?", true);
                } else {
                    d = d.help("this value is a `Result` (the call can fail): handle it with `match`, use `.unwrap_or(default)`, or make this function return `Result[...]` and add `?`");
                    d = d.fix("use `.unwrap()` (stops the program on error)", span.end(), ".unwrap()", false);
                }
            }
            (Type::Option(inner), t) if self.types_compatible(inner, t) => {
                d = d.help("this value may be `None`: test it first (`if x is not None:`), or supply a default with `.unwrap_or(default)`");
            }
            (Type::Float, Type::Int) => d = d.help("convert explicitly: `int(x)` truncates, `round(x)` rounds; use `//` for integer division"),
            (Type::Str, Type::Int) => d = d.help("parse it: `int(s)` returns `Result[int]`, so write `int(s)?` or `int(s).unwrap_or(0)`"),
            (Type::Str, Type::Float) => d = d.help("parse it: `float(s)` returns `Result[float]`, so write `float(s)?` or `float(s).unwrap_or(0.0)`"),
            (Type::Int, Type::Str) | (Type::Float, Type::Str) | (Type::Bool, Type::Str) => d = d.help("convert with `str(x)` or an f-string: f\"{x}\"").fix_edits("wrap in `str(...)`", vec![Edit { span: span.start(), text: "str(".into() }, Edit { span: span.end(), text: ")".into() }], false),
            (Type::List(a), Type::List(b)) if matches!((&**a, &**b), (Type::Int, Type::Float)) => d = d.help("a `list[int]` is not a `list[float]`; build it with float elements, e.g. `[float(x) for x in xs]`"),
            (Type::NoneT, _) => d = d.help(format!("`None` is only allowed where the type is optional: `{}?`", self.show(&to))),
            _ => {}
        }
        self.diags.push(d);
    }

    fn types_compatible(&self, a: &Type, b: &Type) -> bool {
        let a = self.resolve(a);
        let b = self.resolve(b);
        a == b || matches!((&a, &b), (Type::Int, Type::Float)) || matches!(a, Type::Var(_)) || matches!(b, Type::Var(_))
    }

    /// Smallest type both `a` and `b` convert to (for list literals, `if` expressions...).
    pub fn join(&mut self, a: &Type, b: &Type) -> Option<Type> {
        let pa = self.prune(a);
        let pb = self.prune(b);
        match (&pa, &pb) {
            (Type::Never, _) | (Type::Unknown, _) => return Some(pb),
            (_, Type::Never) | (_, Type::Unknown) => return Some(pa),
            (Type::Int, Type::Float) | (Type::Float, Type::Int) => return Some(Type::Float),
            (Type::NoneT, Type::NoneT) => return Some(Type::NoneT),
            (Type::NoneT, other) | (other, Type::NoneT) => return Some(Type::option(other.clone())),
            (Type::Option(x), other) if !matches!(other, Type::Option(_)) => {
                let x = (**x).clone();
                return self.join(&x, other).map(Type::option);
            }
            (other, Type::Option(y)) if !matches!(other, Type::Option(_)) => {
                let y = (**y).clone();
                return self.join(other, &y).map(Type::option);
            }
            // A circle and "some shape" are both shapes.
            (Type::Class(..) | Type::Enum(..), Type::Iface(i)) if self.conforms(&pa, *i).is_ok() => return Some(pb),
            (Type::Iface(i), Type::Class(..) | Type::Enum(..)) if self.conforms(&pb, *i).is_ok() => return Some(pa),
            _ => {}
        }
        if self.unify(&pa, &pb) {
            Some(pa)
        } else {
            None
        }
    }

    // ------------------------------------------------------- declarations

    pub fn with_module<T>(&mut self, m: usize, f: impl FnOnce(&mut Checker<'a>) -> T) -> T {
        let saved = std::mem::replace(&mut self.f, FnCtx::new(0, CtxKind::Const, m, Type::NoneT));
        let out = f(self);
        self.f = saved;
        out
    }

    /// Pass B1: class fields and enum variants.
    fn declare_types(&mut self, m: usize) {
        let class_defs: Vec<(usize, Rc<ast::ClassDef>)> = self.class_defs.iter().enumerate().filter(|(_, (_, mm))| *mm == m).map(|(i, (c, _))| (i, c.clone())).collect();
        for (cid, c) in class_defs {
            // `class Circle(Shape):` names interfaces the class promises to provide; nothing is inherited.
            for base in &c.bases {
                let found = self.with_module(m, |ck| match base.name.split_once('.') {
                    Some((module, member)) => match ck.lookup_item(module) {
                        Some(Item::Module(mi)) => ck.modules[mi].items.get(member).cloned(),
                        _ => None,
                    },
                    None => ck.lookup_item(&base.name),
                });
                match found {
                    Some(Item::Iface(iid)) => self.declared_ifaces.push((cid as u32, iid, base.span)),
                    found => {
                        let what = match found {
                            Some(Item::Class(_)) => format!("inheritance is not supported: `{}` is a class, and a class cannot extend another", base.name),
                            _ => "inheritance is not supported".to_string(),
                        };
                        self.diags.push(Diag::error("E0722", c.bases_span, what).help(
                            "to let several classes be used the same way, declare an `interface` listing their common methods; model alternatives with an `enum` whose variants carry data, and share code with plain functions",
                        ));
                        break;
                    }
                }
            }
            self.tparam_site = Some(TparamSite::new("class", &c.name, &c.type_params));
            let fields: Vec<FieldInfo> = self.with_module(m, |ck| {
                let n = ck.declare_tparams(&[], &c.type_params).len() as u32;
                ck.f.self_ty = Some(Type::Class(cid as u32, std::sync::Arc::new((0..n).map(Type::Param).collect())));
                c.fields.iter().map(|fd| FieldInfo { name: fd.name.name.clone(), ty: ck.resolve_type(&fd.ty), default: None }).collect()
            });
            self.tparam_site = None;
            let mut seen = HashSet::new();
            for fd in &c.fields {
                if !seen.insert(fd.name.name.clone()) {
                    self.err("E0208", fd.name.span, format!("field `{}` is declared twice", fd.name.name));
                }
            }
            self.meta.classes[cid].fields = fields;
        }
        let enum_defs: Vec<(usize, Rc<ast::EnumDef>)> = self.enum_defs.iter().enumerate().filter(|(_, (_, mm))| *mm == m).map(|(i, (c, _))| (i, c.clone())).collect();
        for (eid, e) in enum_defs {
            self.tparam_site = Some(TparamSite::new("enum", &e.name, &e.type_params));
            let variants: Vec<VariantInfo> = self.with_module(m, |ck| {
                let n = ck.declare_tparams(&[], &e.type_params).len() as u32;
                ck.f.self_ty = Some(Type::Enum(eid as u32, std::sync::Arc::new((0..n).map(Type::Param).collect())));
                e.variants
                    .iter()
                    .map(|v| VariantInfo { name: v.name.name.clone(), fields: v.fields.iter().map(|(n, t)| (n.name.clone(), ck.resolve_type(t))).collect() })
                    .collect()
            });
            self.tparam_site = None;
            if variants.is_empty() {
                self.err("E0101", e.name.span, "an enum needs at least one variant");
            }
            // Bare variant names are usable when they do not clash with anything else.
            for (vi, v) in variants.iter().enumerate() {
                if !self.modules[m].items.contains_key(&v.name) {
                    self.modules[m].items.insert(v.name.clone(), Item::Variant(eid as u32, vi as u32));
                } else if let Some(Item::Variant(other, _)) = self.modules[m].items.get(&v.name) {
                    if *other != eid as u32 {
                        // Ambiguous: require qualification.
                        self.modules[m].items.remove(&v.name);
                    }
                }
            }
            self.meta.enums[eid].variants = variants;
        }
    }

    fn make_sig(&mut self, d: &Rc<ast::FuncDef>, m: usize, owner: Owner, owner_tparams: &[ast::Ident], display: String) -> FnSig {
        let mut sig = self.blank_sig(&display, m, d.name.span);
        sig.def = Some(d.clone());
        sig.owner = owner.clone();
        let saved = std::mem::replace(&mut self.f, FnCtx::new(0, CtxKind::Const, m, Type::NoneT));
        // A method's undeclared `T` most likely belongs on its class.
        self.tparam_site = Some(self.owner_site.clone().unwrap_or_else(|| TparamSite::new("def", &d.name, &d.type_params)));
        sig.tparam_names = self.declare_tparams(owner_tparams, &d.type_params);
        sig.ntparams = sig.tparam_names.len() as u32;
        // Inside a generic class `self` is `Stack[T]`: the class applied to its own parameters.
        let own_args = std::sync::Arc::new((0..owner_tparams.len() as u32).map(Type::Param).collect::<Vec<Type>>());
        let self_ty = match &owner {
            Owner::Class(id) => Some(Type::Class(*id, own_args)),
            Owner::Enum(id) => Some(Type::Enum(*id, own_args)),
            Owner::Iface(id) => Some(Type::Iface(*id)),
            Owner::Builtin(name) => Some(match name.as_str() {
                "str" => Type::Str,
                "int" => Type::Int,
                "float" => Type::Float,
                "Json" => Type::Json,
                "list" => Type::list(Type::Param(0)),
                "set" => Type::set(Type::Param(0)),
                "dict" => Type::dict(Type::Param(0), Type::Param(1)),
                "Option" => Type::Option(std::sync::Arc::new(Type::Param(0))),
                "Result" => Type::result(Type::Param(0)),
                _ => Type::Unknown,
            }),
            Owner::None => None,
        };
        self.f.self_ty = self_ty.clone();
        for (i, p) in d.params.iter().enumerate() {
            let is_self = i == 0 && p.name.name == "self" && self_ty.is_some();
            let ty = if is_self {
                sig.is_method = true;
                self_ty.clone().unwrap()
            } else {
                match &p.ty {
                    Some(t) => self.resolve_type(t),
                    None => {
                        let mut diag = Diag::error("E0302", p.name.span, format!("parameter `{}` needs a type annotation", p.name.name));
                        diag = diag.help(format!("write `{}: T` (for example `{}: int`); Iris is statically typed", p.name.name, p.name.name));
                        if p.name.name == "self" {
                            diag = diag.help("`self` is only valid as the first parameter of a method inside a class");
                        }
                        self.diags.push(diag);
                        Type::Unknown
                    }
                }
            };
            sig.params.push(SigParam { name: p.name.name.clone(), ty, default: None, default_ast: p.default.clone(), is_mut: p.is_mut, span: p.name.span });
        }
        let mut seen = HashSet::new();
        for p in &d.params {
            if !seen.insert(p.name.name.clone()) {
                self.err("E0208", p.name.span, format!("duplicate parameter `{}`", p.name.name));
            }
        }
        sig.ret = match &d.ret {
            Some(t) => {
                sig.has_ret = true;
                sig.ret_span = t.span;
                self.resolve_type(t)
            }
            None => Type::NoneT,
        };
        if d.ret.is_none() {
            sig.ret_span = d.uses_span;
        }
        sig.has_uses = d.has_uses;
        sig.uses_span = d.uses_span;
        for u in &d.uses {
            match effect_bit(&u.name) {
                Some(bit) => sig.declared_fx |= bit,
                None => {
                    let names: Vec<&str> = EFFECT_NAMES.iter().map(|(n, _)| *n).collect();
                    let mut diag = Diag::error("E0503", u.span, format!("unknown effect `{}`", u.name)).help(format!("effects are: {}", names.join(", ")));
                    if let Some(s) = closest(&u.name, names.iter().copied()) {
                        diag = diag.fix(format!("did you mean `{}`?", s), u.span, s, true);
                    }
                    self.diags.push(diag);
                }
            }
        }
        self.f = saved;
        self.tparam_site = None;
        sig
    }

    /// Pass B2: function, method and goal signatures.
    fn declare_sigs(&mut self, m: usize) {
        let module_ast = self.modules[m].ast.clone();
        let is_prelude = self.modules[m].is_prelude;
        for s in &module_ast.stmts {
            match &s.kind {
                StmtKind::FuncDef(d) => {
                    let fid = if is_prelude && d.name.name.contains('.') {
                        let (ns, member) = d.name.name.split_once('.').unwrap();
                        self.namespaces[ns][member]
                    } else {
                        match self.modules[m].items.get(&d.name.name) {
                            Some(Item::Fn(f)) => *f,
                            _ => continue,
                        }
                    };
                    if !Rc::ptr_eq(self.sigs[fid as usize].def.as_ref().unwrap(), d) {
                        continue; // duplicate definition, already reported
                    }
                    let mut sig = self.make_sig(d, m, Owner::None, &[], d.name.name.clone());
                    if d.is_extern {
                        sig.builtin = builtin_by_name(&d.name.name);
                        if sig.builtin.is_none() {
                            self.err("E0002", d.name.span, format!("internal: no runtime implementation for `{}`", d.name.name));
                        }
                    }
                    self.fns[fid as usize].doc = d.doc.clone();
                    self.sigs[fid as usize] = sig;
                }
                StmtKind::ClassDef(c) => {
                    let owner = if c.is_extern {
                        Owner::Builtin(c.name.name.clone())
                    } else {
                        match self.modules[m].items.get(&c.name.name) {
                            Some(Item::Class(id)) => Owner::Class(*id),
                            _ => continue,
                        }
                    };
                    self.owner_site = if c.is_extern { None } else { Some(TparamSite::new("class", &c.name, &c.type_params)) };
                    for d in &c.methods {
                        let display = format!("{}.{}", c.name.name, d.name.name);
                        let mut sig = self.make_sig(d, m, owner.clone(), &c.type_params, display.clone());
                        if d.is_extern {
                            sig.builtin = builtin_by_name(&display);
                            if sig.builtin.is_none() {
                                self.err("E0002", d.name.span, format!("internal: no runtime implementation for `{}`", display));
                            }
                        }
                        let fid = self.new_fn(sig);
                        self.fns[fid as usize].doc = d.doc.clone();
                        match &owner {
                            Owner::Class(id) => {
                                let id = *id as usize;
                                if self.meta.classes[id].methods.contains_key(&d.name.name) || self.meta.classes[id].field_index(&d.name.name).is_some() {
                                    self.err("E0208", d.name.span, format!("`{}` is already defined in class `{}`", d.name.name, c.name.name));
                                }
                                self.meta.classes[id].methods.insert(d.name.name.clone(), fid);
                            }
                            Owner::Builtin(name) => {
                                self.builtin_methods.insert((name.clone(), d.name.name.clone()), fid);
                            }
                            _ => {}
                        }
                    }
                    self.owner_site = None;
                }
                StmtKind::InterfaceDef(i) => {
                    let Some(Item::Iface(id)) = self.modules[m].items.get(&i.name.name).cloned() else { continue };
                    if let Some(tp) = i.type_params.first() {
                        self.diags.push(
                            Diag::error("E0309", tp.span, "an interface cannot have type parameters yet")
                                .help("write its methods with concrete types; a generic class can still provide it (`Stack[int]` where the interface speaks of `int`)"),
                        );
                    }
                    for d in &i.methods {
                        let display = format!("{}.{}", i.name.name, d.name.name);
                        let mut sig = self.make_sig(d, m, Owner::Iface(id), &[], display);
                        sig.is_abstract = true;
                        if !sig.is_method {
                            self.diags.push(
                                Diag::error("E0727", d.name.span, format!("interface method `{}` must take `self` first", d.name.name))
                                    .help(format!("write `def {}(self, ...)`: an interface describes what can be asked of a value", d.name.name)),
                            );
                        }
                        if let Some(tp) = d.type_params.first() {
                            self.err("E0309", tp.span, "an interface method cannot have type parameters of its own");
                        }
                        if self.meta.ifaces[id as usize].method_index(&d.name.name).is_some() {
                            self.err("E0208", d.name.span, format!("`{}` is already declared in interface `{}`", d.name.name, i.name.name));
                            continue;
                        }
                        let params: Vec<ParamInfo> = sig.params.iter().map(|p| ParamInfo { name: p.name.clone(), ty: p.ty.clone(), is_mut: p.is_mut }).collect();
                        let ret = sig.ret.clone();
                        let fid = self.new_fn(sig);
                        let f = &mut self.fns[fid as usize];
                        f.doc = d.doc.clone();
                        f.params = params;
                        f.ret = ret;
                        self.meta.ifaces[id as usize].methods.push(IfaceMethod { name: d.name.name.clone(), func: fid });
                    }
                }
                StmtKind::EnumDef(e) => {
                    let Some(Item::Enum(id)) = self.modules[m].items.get(&e.name.name).cloned() else { continue };
                    self.owner_site = Some(TparamSite::new("enum", &e.name, &e.type_params));
                    for d in &e.methods {
                        let display = format!("{}.{}", e.name.name, d.name.name);
                        let sig = self.make_sig(d, m, Owner::Enum(id), &e.type_params, display);
                        let fid = self.new_fn(sig);
                        self.fns[fid as usize].doc = d.doc.clone();
                        self.meta.enums[id as usize].methods.insert(d.name.name.clone(), fid);
                    }
                    self.owner_site = None;
                }
                _ => {}
            }
        }
        // Goal signatures.
        for gid in 0..self.goals.len() {
            if self.goals[gid].module != m {
                continue;
            }
            let g = self.goal_defs[gid].clone();
            let saved = std::mem::replace(&mut self.f, FnCtx::new(0, CtxKind::Const, m, Type::NoneT));
            let mut params = Vec::new();
            for p in &g.params {
                let ty = match &p.ty {
                    Some(t) => self.resolve_type(t),
                    None => {
                        self.diags.push(Diag::error("E0302", p.name.span, format!("parameter `{}` needs a type annotation", p.name.name)));
                        Type::Unknown
                    }
                };
                if p.default.is_some() {
                    self.err("E0606", p.name.span, "goal parameters cannot have default values");
                }
                params.push(ParamInfo { name: p.name.name.clone(), ty, is_mut: p.is_mut });
            }
            let ret = match &g.ret {
                Some(t) => self.resolve_type(t),
                None => Type::NoneT,
            };
            let mut allowed = 0;
            for u in &g.uses {
                match effect_bit(&u.name) {
                    Some(bit) => allowed |= bit,
                    None => self.err("E0503", u.span, format!("unknown effect `{}`", u.name)),
                }
            }
            self.f = saved;
            // Mode: explicit `mode = "..."`, else actions when a tool-bearing parameter is present.
            let has_tool_param = params.iter().any(|p| p.ty == Type::class(self.page_class));
            let mut mode = if has_tool_param || allowed & FX_BROWSER != 0 { GoalMode::Actions } else { GoalMode::Value };
            for (key, value) in &g.settings {
                if key.name == "mode" {
                    match &value.kind {
                        ExprKind::Str(s) if s == "value" => mode = GoalMode::Value,
                        ExprKind::Str(s) if s == "code" => mode = GoalMode::Code,
                        ExprKind::Str(s) if s == "actions" => mode = GoalMode::Actions,
                        _ => self.diags.push(
                            Diag::error("E0602", value.span, "`mode` must be one of the string literals \"value\", \"code\" or \"actions\"")
                                .help("\"value\": the model answers per call; \"code\": the model writes a function once; \"actions\": the model drives tools step by step"),
                        ),
                    }
                }
            }
            if mode == GoalMode::Actions && !has_tool_param {
                self.diags.push(
                    Diag::error("E0607", g.name.span, "an `actions` goal needs a tool to act with")
                        .help("add a `page: Page` parameter (open one with `browser.open(url)?`) so the model can click, fill and read"),
                );
            }
            if mode == GoalMode::Actions {
                allowed |= FX_BROWSER;
            }
            if mode != GoalMode::Code && ret.has_iface() {
                let span = g.ret.as_ref().map(|t| t.span).unwrap_or(g.name.span);
                self.diags.push(
                    Diag::error("E0351", span, format!("a goal cannot return the interface type `{}`", ret.show(&self.meta)))
                        .help("the model's answer arrives as JSON, which does not say which class to build: return a class, or an `enum` whose variants name the alternatives"),
                );
            }
            let goal = &mut self.goals[gid];
            goal.params = params;
            goal.ret = ret;
            goal.mode = mode;
            goal.allowed_effects = allowed;
        }
    }

    /// Pass C: default values of parameters and fields.
    fn declare_defaults(&mut self) {
        for fid in 0..self.sigs.len() {
            let m = self.sigs[fid].module;
            for pi in 0..self.sigs[fid].params.len() {
                let Some(ast_default) = self.sigs[fid].params[pi].default_ast.clone() else { continue };
                let ty = self.sigs[fid].params[pi].ty.clone();
                let tparam_names = self.sigs[fid].tparam_names.clone();
                let ce = self.with_module(m, |ck| {
                    for (i, name) in tparam_names.iter().enumerate() {
                        ck.f.tparams.entry(name.clone()).or_insert(i as u32);
                    }
                    let (ce, got) = ck.expr(&ast_default, Some(&ty));
                    ck.coerce(ce, &got, &ty, ast_default.span, "default value")
                });
                self.sigs[fid].params[pi].default = Some(fold_const(ce));
            }
        }
        for cid in 0..self.class_defs.len() {
            let (c, m) = self.class_defs[cid].clone();
            for (fi, fd) in c.fields.iter().enumerate() {
                let Some(d) = &fd.default else { continue };
                let ty = self.meta.classes[cid].fields[fi].ty.clone();
                let tparam_names = self.meta.classes[cid].tparams.clone();
                let ce = self.with_module(m, |ck| {
                    for (i, name) in tparam_names.iter().enumerate() {
                        ck.f.tparams.entry(name.clone()).or_insert(i as u32);
                    }
                    let (ce, got) = ck.expr(d, Some(&ty));
                    ck.coerce(ce, &got, &ty, d.span, "default value")
                });
                self.meta.classes[cid].fields[fi].default = Some(fold_const(ce));
            }
        }
    }

    // ---------------------------------------------------- function bodies

    pub fn declare_var(&mut self, name: &str, ty: Type, kind: VarKind, span: Span, mut_fix: Option<Span>) -> Root {
        let root = if self.f.kind == CtxKind::Init && self.f.global_names.contains(name) {
            match self.modules[self.f.module].items.get(name) {
                Some(Item::Global(g)) => {
                    let g = *g;
                    self.globals[g as usize].ty = Some(ty.clone());
                    Root::Global(g)
                }
                _ => Root::Local(self.f.alloc_slot_ty(ty.clone())),
            }
        } else {
            Root::Local(self.f.alloc_slot_ty(ty.clone()))
        };
        let idx = self.f.assigned.len();
        self.f.assigned.push(false);
        self.f.narrowed.push(None);
        self.f.vars.insert(name.to_string(), VarInfo { root, ty, kind, idx, span, mut_fix });
        root
    }

    pub fn mark_assigned(&mut self, name: &str) {
        if let Some(v) = self.f.vars.get(name) {
            let idx = v.idx;
            self.f.assigned[idx] = true;
        }
    }

    fn finish_ctx(&mut self, fid: FnId, body: Vec<CStmt>) {
        // Every local must have a fully inferred type.
        let vars: Vec<(String, VarInfo)> = self.f.vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (name, v) in vars {
            if self.resolve(&v.ty).has_vars() && v.kind != VarKind::Capture {
                let resolved = self.resolve(&v.ty);
                let help = match &resolved {
                    // A generic class whose type arguments nothing determined: name them as the class does.
                    Type::Class(..) | Type::Enum(..) => {
                        let (generic, tparams) = match &resolved {
                            Type::Class(id, _) => (self.meta.classes[*id as usize].name.clone(), self.meta.classes[*id as usize].tparams.clone()),
                            Type::Enum(id, _) => (self.meta.enums[*id as usize].name.clone(), self.meta.enums[*id as usize].tparams.clone()),
                            _ => unreachable!(),
                        };
                        format!(
                            "nothing here says what the `{}` holds: annotate it, e.g. `{}: {}[{}] = ...` with `{}` replaced by real types (as in `list[int]`)",
                            generic,
                            name,
                            generic,
                            tparams.join(", "),
                            tparams.join("`, `")
                        )
                    }
                    _ => format!("annotate it, e.g. `{}: {} = ...` with the element type filled in", name, self.show(&v.ty).replace('_', "T")),
                };
                self.diags.push(Diag::error("E0311", v.span, format!("cannot infer the type of `{}`", name)).help(help));
            }
        }
        let f = &mut self.fns[fid as usize];
        f.body = body;
        f.nslots = self.f.nslots;
        f.slot_types = self.f.slot_types.clone();
        f.capture_slots = self.f.captures.iter().map(|(s, _)| *s).collect();
    }

    fn check_function(&mut self, fid: FnId) {
        let sig = self.sigs[fid as usize].clone();
        let Some(def) = sig.def.clone() else { return };
        let mut ctx = FnCtx::new(fid, CtxKind::Func, sig.module, sig.ret.clone());
        for (i, name) in sig.tparam_names.iter().enumerate() {
            ctx.tparams.insert(name.clone(), i as u32);
        }
        let saved = std::mem::replace(&mut self.f, ctx);
        for (i, p) in sig.params.iter().enumerate() {
            let is_self = sig.is_method && i == 0;
            let kind = match (is_self, p.is_mut) {
                (true, true) => VarKind::MutSelf,
                (true, false) => VarKind::SelfParam,
                (false, true) => VarKind::MutParam,
                (false, false) => VarKind::Param,
            };
            self.declare_var(&p.name, p.ty.clone(), kind, p.span, Some(p.span.start()));
            self.mark_assigned(&p.name);
        }
        if sig.is_method {
            self.f.self_ty = Some(sig.params[0].ty.clone());
        }
        let hole = matches!(def.body.as_slice(), [ast::Stmt { kind: StmtKind::Expr(ast::Expr { kind: ExprKind::Ellipsis, .. }), .. }]);
        if hole {
            self.diags.push(
                Diag::error("E0611", def.name.span, format!("function `{}` has no implementation (`...`)", def.name.name)).help(format!(
                    "write the body, or let a model write it: declare `goal {}(...) -> T:` with `mode = \"code\"` and `check` lines, then run `iris solve`",
                    def.name.name
                )),
            );
        }
        let (mut body, diverges) = self.block(&def.body);
        if !diverges && !hole {
            self.implicit_return(&mut body, def.name.span, &def.name.name);
        }
        self.finish_ctx(fid, body);
        let f = &mut self.fns[fid as usize];
        f.params = sig.params.iter().map(|p| ParamInfo { name: p.name.clone(), ty: p.ty.clone(), is_mut: p.is_mut }).collect();
        f.ret = sig.ret.clone();
        self.f = saved;
    }

    /// A function body that can fall off the end.
    fn implicit_return(&mut self, body: &mut Vec<CStmt>, span: Span, name: &str) {
        match self.prune(&self.f.ret.clone()) {
            Type::NoneT | Type::Option(_) | Type::Unknown | Type::Never => {}
            Type::Result(inner) if matches!(self.prune(&inner), Type::NoneT | Type::Unknown) => {
                body.push(CStmt::Return(Some(CExpr::MkOk(Box::new(CExpr::Const(Value::None))))));
            }
            other => {
                let shown = self.show(&other);
                self.diags.push(
                    Diag::error("E0320", span, format!("`{}` must return `{}` on every path, but its body can end without a `return`", name, shown))
                        .help("add a final `return` (or make every branch return)"),
                );
            }
        }
    }

    fn check_init(&mut self, m: usize) {
        let module_ast = self.modules[m].ast.clone();
        let fid = self.modules[m].init_fn;
        let mut ctx = FnCtx::new(fid, CtxKind::Init, m, Type::result(Type::NoneT));
        ctx.global_names = self.modules[m].items.iter().filter(|(_, it)| matches!(it, Item::Global(_))).map(|(k, _)| k.clone()).collect();
        let saved = std::mem::replace(&mut self.f, ctx);
        let stmts: Vec<ast::Stmt> = module_ast.stmts.iter().filter(|s| !is_decl(&s.kind)).cloned().collect();
        let mut body = Vec::new();
        let mut const_body = Vec::new();
        let mut diverges = false;
        for s in &stmts {
            let before = body.len();
            if self.stmt(s, &mut body) {
                diverges = true;
            }
            let is_const = matches!(&s.kind, StmtKind::Assign { target, .. } if matches!(target.kind, ExprKind::Name(_)));
            if is_const {
                const_body.extend(body[before..].iter().cloned());
            }
        }
        if !diverges {
            body.push(CStmt::Return(Some(CExpr::MkOk(Box::new(CExpr::Const(Value::None))))));
        }
        const_body.push(CStmt::Return(Some(CExpr::MkOk(Box::new(CExpr::Const(Value::None))))));
        self.finish_ctx(fid, body);
        self.fns[fid as usize].ret = Type::result(Type::NoneT);
        let cfid = self.modules[m].const_init_fn as usize;
        self.fns[cfid].body = const_body;
        self.fns[cfid].nslots = self.fns[fid as usize].nslots;
        self.fns[cfid].slot_types = self.fns[fid as usize].slot_types.clone();
        self.fns[cfid].ret = Type::result(Type::NoneT);
        self.f = saved;
    }

    fn check_tests(&mut self, m: usize) {
        let module_ast = self.modules[m].ast.clone();
        for s in &module_ast.stmts {
            let StmtKind::TestDef(t) = &s.kind else { continue };
            let mut sig = self.blank_sig(&format!("test \"{}\"", t.name), m, t.span);
            sig.is_root = true;
            sig.ret = Type::result(Type::NoneT);
            let fid = self.new_fn(sig);
            let ctx = FnCtx::new(fid, CtxKind::Test, m, Type::result(Type::NoneT));
            let saved = std::mem::replace(&mut self.f, ctx);
            let (mut body, diverges) = self.block(&t.body);
            if !diverges {
                body.push(CStmt::Return(Some(CExpr::MkOk(Box::new(CExpr::Const(Value::None))))));
            }
            self.finish_ctx(fid, body);
            self.fns[fid as usize].ret = Type::result(Type::NoneT);
            self.f = saved;
            self.tests.push(TestInfo { name: t.name.clone(), func: fid, span: t.span });
        }
    }

    // -------------------------------------------------------------- goals

    fn check_goal(&mut self, gid: usize) {
        let g = self.goal_defs[gid].clone();
        let goal = self.goals[gid].clone();
        // A scratch function owns the frame used to evaluate settings and checks.
        let mut sig = self.blank_sig(&format!("goal {}", goal.name), goal.module, g.span);
        sig.is_root = true;
        let fid = self.new_fn(sig);
        let ctx = FnCtx::new(fid, CtxKind::Goal, goal.module, Type::NoneT);
        let saved = std::mem::replace(&mut self.f, ctx);
        for (i, p) in goal.params.iter().enumerate() {
            let span = g.params[i].name.span;
            self.declare_var(&p.name, p.ty.clone(), VarKind::MutParam, span, None);
            self.mark_assigned(&p.name);
        }
        let mut result_slot = 0;
        if goal.mode != GoalMode::Code {
            if let Root::Local(s) = self.declare_var("result", goal.ret.clone(), VarKind::Local, g.name.span, None) {
                result_slot = s;
            }
            self.mark_assigned("result");
        }
        let mut settings = Vec::new();
        const KEYS: &[(&str, &str)] = &[
            ("mode", "str"),
            ("model", "str"),
            ("provider", "str"),
            ("attempts", "int"),
            ("steps", "int"),
            ("budget", "int"),
            ("max_tokens", "int"),
            ("timeout", "float"),
            ("temperature", "float"),
            ("effort", "str"),
            ("start", "str"),
            ("context", "str"),
            ("freeze", "bool"),
            ("heal", "bool"),
        ];
        for (key, value) in &g.settings {
            let Some((_, kind)) = KEYS.iter().find(|(k, _)| *k == key.name) else {
                let mut d = Diag::error("E0602", key.span, format!("unknown goal setting `{}`", key.name))
                    .help(format!("settings are: {}", KEYS.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ")));
                if let Some(s) = closest(&key.name, KEYS.iter().map(|(k, _)| *k)) {
                    d = d.fix(format!("did you mean `{}`?", s), key.span, s, true);
                }
                self.diags.push(d);
                continue;
            };
            let want = match *kind {
                "str" => Type::Str,
                "int" => Type::Int,
                "bool" => Type::Bool,
                _ => Type::Float,
            };
            let (ce, got) = self.expr(value, Some(&want));
            let ce = self.coerce(ce, &got, &want, value.span, &format!("goal setting `{}`", key.name));
            settings.push((key.name.clone(), ce));
        }
        let mut checks = Vec::new();
        for c in &g.checks {
            let plan = self.check_plan(&c.expr);
            let msg = c.msg.as_ref().map(|m| {
                let (ce, got) = self.expr(m, Some(&Type::Str));
                self.coerce(ce, &got, &Type::Str, m.span, "check message")
            });
            checks.push(CheckInfo { src: c.src.clone(), msg, plan, span: c.span });
        }
        if checks.is_empty() {
            self.diags.push(
                Diag::error("E0608", g.name.span, format!("goal `{}` has no `check` lines, so nothing measures whether it was met", goal.name))
                    .help("add at least one `check <condition>` that is true exactly when the goal is achieved"),
            );
        }
        if goal.mode == GoalMode::Code {
            for p in &goal.params {
                if p.is_mut {
                    self.err("E0606", g.name.span, "code goals cannot have `mut` parameters");
                }
            }
        }
        self.finish_ctx(fid, Vec::new());
        let nslots = self.f.nslots;
        self.f = saved;
        // Code mode: the implementation must match the goal's signature exactly.
        if let Some(impl_fid) = goal.impl_fn {
            let isig = self.sigs[impl_fid as usize].clone();
            let mut ok = isig.params.len() == goal.params.len() && self.resolve(&isig.ret) == self.resolve(&goal.ret);
            if ok {
                for (a, b) in isig.params.iter().zip(goal.params.iter()) {
                    if a.name != b.name || self.resolve(&a.ty) != self.resolve(&b.ty) || a.is_mut {
                        ok = false;
                    }
                }
            }
            if !ok {
                let want: Vec<String> = goal.params.iter().map(|p| format!("{}: {}", p.name, self.show(&p.ty))).collect();
                self.diags.push(
                    Diag::error("E0604", isig.span, format!("the implementation's signature does not match goal `{}`", goal.name)).help(format!(
                        "it must be exactly `def {}({}) -> {}:`",
                        goal.name,
                        want.join(", "),
                        self.show(&goal.ret)
                    )),
                );
            }
        }
        let goal = &mut self.goals[gid];
        goal.settings = settings;
        goal.checks = checks;
        goal.nslots = nslots;
        goal.result_slot = result_slot;
    }

    /// Split a check into measurable parts.
    fn check_plan(&mut self, e: &ast::Expr) -> CheckPlan {
        match &e.kind {
            ExprKind::And(a, b) => {
                let mut parts = Vec::new();
                for side in [a, b] {
                    match self.check_plan(side) {
                        CheckPlan::All(mut inner) => parts.append(&mut inner),
                        other => parts.push(other),
                    }
                }
                CheckPlan::All(parts)
            }
            ExprKind::Compare(left, rest) if rest.len() == 1 => {
                let (op, right) = &rest[0];
                let lhs_src = self.sources.snippet(left.span).to_string();
                let rhs_src = self.sources.snippet(right.span).to_string();
                match op {
                    ast::CmpOp::In | ast::CmpOp::NotIn => {
                        let (item, container) = self.membership_parts(left, right);
                        CheckPlan::In { item, container, negated: *op == ast::CmpOp::NotIn, item_src: lhs_src, container_src: rhs_src }
                    }
                    _ => {
                        let (op, lhs, rhs) = self.compare_parts(left, *op, right, e.span);
                        CheckPlan::Cmp { op, lhs, rhs, lhs_src, rhs_src }
                    }
                }
            }
            ExprKind::Call { func, args } if matches!(&func.kind, ExprKind::Name(n) if n == "all") && args.len() == 1 && args[0].name.is_none() && !self.f.vars.contains_key("all") && matches!(args[0].value.kind, ExprKind::ListComp { .. }) => {
                // `all(cond for x in xs)`: measure every element so the report can name the offenders.
                let ExprKind::ListComp { elt, clauses } = &args[0].value.kind else { unreachable!() };
                let (cclauses, scope) = self.comp_enter(clauses);
                let mut names = HashSet::new();
                for c in clauses {
                    crate::check_expr::collect_target_names(&c.target, &mut names);
                }
                let mut binds: Vec<(String, Root)> = names.into_iter().filter_map(|n| self.f.vars.get(&n).map(|v| (n, v.root))).collect();
                binds.sort_by(|a, b| a.0.cmp(&b.0));
                let inner = self.check_plan(elt);
                self.comp_exit(scope);
                CheckPlan::ForAll { clauses: cclauses, inner: Box::new(inner), binds }
            }
            _ => {
                let (ce, _, _) = self.cond(e);
                CheckPlan::Bool(ce)
            }
        }
    }

    // ------------------------------------------------------------ effects

    pub fn add_effect(&mut self, fx: u32) {
        let fid = self.f.fid as usize;
        self.fx_direct[fid] |= fx;
    }

    pub fn add_callee(&mut self, callee: FnId) {
        let fid = self.f.fid as usize;
        self.callees[fid].push(callee);
    }

    fn propagate_effects(&self) -> Vec<u32> {
        let mut fx = self.fx_direct.clone();
        for (i, sig) in self.sigs.iter().enumerate() {
            // A call through an interface may do whatever the interface method declares.
            if sig.builtin.is_some() || sig.is_abstract {
                fx[i] |= sig.declared_fx;
            }
        }
        loop {
            let mut changed = false;
            for i in 0..fx.len() {
                let mut acc = fx[i];
                for &c in &self.callees[i] {
                    acc |= fx[c as usize];
                }
                if acc != fx[i] {
                    fx[i] = acc;
                    changed = true;
                }
            }
            if !changed {
                return fx;
            }
        }
    }

    /// Find one concrete reason a function has an effect (for the message).
    fn effect_reason(&self, fid: usize, bit: u32, fx: &[u32]) -> String {
        for &c in &self.callees[fid] {
            if fx[c as usize] & bit != 0 {
                return format!("it calls `{}`", self.sigs[c as usize].name);
            }
        }
        "it calls a goal or built-in that needs it".to_string()
    }

    fn check_effects(&mut self) {
        let fx = self.propagate_effects();
        self.check_iface_effects(&fx);
        for fid in 0..self.sigs.len() {
            let sig = &self.sigs[fid];
            if sig.is_root || sig.builtin.is_some() || sig.def.is_none() || sig.is_abstract {
                continue;
            }
            let impl_goal = self.goals.iter().find(|g| g.impl_fn == Some(fid as FnId)).cloned();
            if let Some(goal) = impl_goal {
                // Model-written code: sandboxed to the goal's declared effects.
                let extra = fx[fid] & !goal.allowed_effects;
                if extra != 0 {
                    let reason = self.effect_reason(fid, extra & extra.wrapping_neg(), &fx);
                    self.diags.push(
                        Diag::error("E0603", sig.span, format!("this implementation uses `{}`, which goal `{}` does not allow", effects_show(extra), goal.name)).help(format!(
                            "{}; the goal allows: {}. Solve it with pure computation only",
                            reason,
                            effects_show(goal.allowed_effects)
                        )),
                    );
                }
                continue;
            }
            if self.impl_files.contains_key(&sig.span.file) {
                continue; // helper inside a goal implementation; covered through the main function
            }
            let missing = fx[fid] & !sig.declared_fx;
            if missing != 0 {
                let names = effect_list(missing);
                let reason = self.effect_reason(fid, missing & missing.wrapping_neg(), &fx);
                let text = if sig.has_uses { format!(", {}", names.join(", ")) } else { format!(" uses {}", names.join(", ")) };
                self.diags.push(
                    Diag::error("E0501", sig.span, format!("function `{}` performs `{}` but does not declare it", sig.name, names.join(", ")))
                        .help(format!("{}; every function lists its effects after the signature so reviewers can see what code may touch", reason))
                        .fix(format!("declare `uses {}`", names.join(", ")), sig.uses_span, text, true),
                );
            }
        }
    }

    /// A class used through an interface may do no more than the interface method declares:
    /// callers see only the interface.
    fn check_iface_effects(&mut self, fx: &[u32]) {
        let mut uses: Vec<(bool, u32, u32)> = self.iface_uses.iter().cloned().collect();
        uses.sort();
        for (is_enum, id, iid) in uses {
            let iface = self.meta.ifaces[iid as usize].clone();
            let (owner, methods) = if is_enum {
                (self.meta.enums[id as usize].name.clone(), self.meta.enums[id as usize].methods.clone())
            } else {
                (self.meta.classes[id as usize].name.clone(), self.meta.classes[id as usize].methods.clone())
            };
            for m in &iface.methods {
                let Some(&fid) = methods.get(&m.name) else { continue };
                let want = self.sigs[m.func as usize].clone();
                let extra = fx[fid as usize] & !want.declared_fx;
                if extra == 0 {
                    continue;
                }
                let names = effect_list(extra);
                let text = if want.has_uses { format!(", {}", names.join(", ")) } else { format!(" uses {}", names.join(", ")) };
                let reason = self.effect_reason(fid as usize, extra & extra.wrapping_neg(), fx);
                self.diags.push(
                    Diag::error("E0502", self.sigs[fid as usize].span, format!("`{}.{}` performs `{}`, but it is used as `{}.{}`, which does not declare it", owner, m.name, names.join(", "), iface.name, m.name))
                        .help(format!("{}; code that holds a `{}` sees only the interface, so the interface method must list every effect its classes may have", reason, iface.name))
                        .fix(format!("declare `uses {}` on `{}.{}`", names.join(", "), iface.name, m.name), want.uses_span, text, true),
                );
            }
        }
    }

    // --------------------------------------------------------- statements

    pub fn block(&mut self, stmts: &[ast::Stmt]) -> (Vec<CStmt>, bool) {
        let mut out = Vec::new();
        let mut diverges = false;
        for s in stmts {
            if self.stmt(s, &mut out) {
                diverges = true;
            }
        }
        (out, diverges)
    }

    fn flow_save(&self) -> (Vec<bool>, Vec<Option<Type>>) {
        (self.f.assigned.clone(), self.f.narrowed.clone())
    }

    fn flow_restore(&mut self, saved: &(Vec<bool>, Vec<Option<Type>>)) {
        // Variables declared since the snapshot keep their (unassigned) state.
        for (i, v) in saved.0.iter().enumerate() {
            self.f.assigned[i] = *v;
        }
        for i in saved.0.len()..self.f.assigned.len() {
            self.f.assigned[i] = false;
        }
        for (i, v) in saved.1.iter().enumerate() {
            self.f.narrowed[i] = v.clone();
        }
        for i in saved.1.len()..self.f.narrowed.len() {
            self.f.narrowed[i] = None;
        }
    }

    fn flow_merge(&mut self, a: &(Vec<bool>, Vec<Option<Type>>), b: &(Vec<bool>, Vec<Option<Type>>)) {
        let n = self.f.assigned.len();
        for i in 0..n {
            let x = a.0.get(i).copied().unwrap_or(false);
            let y = b.0.get(i).copied().unwrap_or(false);
            self.f.assigned[i] = x && y;
            let nx = a.1.get(i).cloned().flatten();
            let ny = b.1.get(i).cloned().flatten();
            self.f.narrowed[i] = if nx == ny { nx } else { None };
        }
    }

    pub fn apply_narrows(&mut self, narrows: &[(String, Type)]) {
        for (name, ty) in narrows {
            if let Some(v) = self.f.vars.get(name) {
                let idx = v.idx;
                self.f.narrowed[idx] = Some(ty.clone());
            }
        }
    }

    fn drop_narrows_for(&mut self, names: &HashSet<String>) {
        for name in names {
            if let Some(v) = self.f.vars.get(name) {
                let idx = v.idx;
                self.f.narrowed[idx] = None;
            }
        }
    }

    fn store(root: Root, ce: CExpr) -> CStmt {
        CStmt::Store(root, ce)
    }

    /// Returns true when control cannot continue past this statement.
    fn stmt(&mut self, s: &ast::Stmt, out: &mut Vec<CStmt>) -> bool {
        match &s.kind {
            StmtKind::Pass | StmtKind::Error => false,
            StmtKind::Expr(e) => {
                if matches!(e.kind, ExprKind::Str(_) | ExprKind::Ellipsis) {
                    return false;
                }
                let (ce, ty) = self.expr(e, None);
                let ty = self.prune(&ty);
                if let Type::Result(_) = ty {
                    let mut d = Diag::error("E0330", e.span, "this call returns a `Result` that is ignored, so a failure would go unnoticed");
                    if self.in_result_fn() {
                        d = d.help("add `?` to propagate the error").fix("add `?`", e.span.end(), "?", true);
                    } else {
                        d = d.help("handle it with `match`, or make this function return `Result[...]` and add `?`; write `_ = call()` to ignore it on purpose");
                    }
                    self.diags.push(d);
                }
                out.push(CStmt::Expr(ce));
                matches!(ty, Type::Never)
            }
            StmtKind::Assign { target, ty, value } => {
                if let Some(name) = typevar_decl(s) {
                    if self.lookup_item("TypeVar").is_none() {
                        // Python before 3.12: `T = TypeVar("T")`. Iris declares type parameters where they are used.
                        let line = match self.sources.file(s.span.file) {
                            Some(f) => {
                                // The whole line, including its line break (the statement's own span may already reach into the next line).
                                let end = value.span.hi as usize;
                                let lo = f.text[..s.span.lo as usize].rfind('\n').map(|i| i + 1).unwrap_or(0);
                                let hi = f.text[end..].find('\n').map(|i| end + i + 1).unwrap_or(f.text.len());
                                Span::new(s.span.file, lo as u32, hi as u32)
                            }
                            None => s.span,
                        };
                        self.diags.push(
                            Diag::error("E0726", target.span.to(value.span), format!("type parameters are not variables: `{}` is declared where it is used", name))
                                .help(format!("write it in brackets after the name of the function or class that uses it: `def first[{}](xs: list[{}]) -> {}:`, `class Stack[{}]:`", name, name, name, name))
                                .fix("remove this line", line, "", true),
                        );
                        return false;
                    }
                }
                self.assign(target, ty.as_ref(), value, s.span, out);
                false
            }
            StmtKind::AugAssign { target, op, value } => {
                self.aug_assign(target, *op, value, s.span, out);
                false
            }
            StmtKind::If { cond, then, els } if matches!(cond.kind, ExprKind::Bool(true)) && els.is_empty() => {
                // `if True:` (also what the parser produces when it recovers from `try:`/`with`): a plain block.
                let (body, div) = self.block(then);
                out.extend(body);
                div
            }
            StmtKind::If { cond, then, els } => {
                let (c, t_narrow, f_narrow) = self.cond(cond);
                let before = self.flow_save();
                self.apply_narrows(&t_narrow);
                let (then_body, then_div) = self.block(then);
                let after_then = self.flow_save();
                self.flow_restore(&before);
                self.apply_narrows(&f_narrow);
                let (else_body, else_div) = self.block(els);
                let after_else = self.flow_save();
                match (then_div, else_div) {
                    (true, true) => {}
                    (true, false) => self.flow_restore(&after_else),
                    (false, true) => self.flow_restore(&after_then),
                    (false, false) => self.flow_merge(&after_then, &after_else),
                }
                out.push(CStmt::If(c, then_body, else_body));
                then_div && else_div
            }
            StmtKind::While { cond, body } => {
                let mut touched = HashSet::new();
                assigned_names(body, &mut touched);
                self.drop_narrows_for(&touched);
                let (c, t_narrow, _) = self.cond(cond);
                let before = self.flow_save();
                self.apply_narrows(&t_narrow);
                self.f.loop_depth += 1;
                let (b, _) = self.block(body);
                self.f.loop_depth -= 1;
                self.flow_restore(&before);
                let infinite = matches!(c, CExpr::Const(Value::Bool(true))) && !contains_break(body);
                out.push(CStmt::While(c, b));
                infinite
            }
            StmtKind::For { target, iter, iter_mut, body } => {
                self.for_loop(target, iter, *iter_mut, body, s.span, out);
                false
            }
            StmtKind::Return(value) => {
                let ret = self.f.ret.clone();
                match value {
                    None => {
                        match self.prune(&ret) {
                            Type::NoneT | Type::Option(_) | Type::Unknown => out.push(CStmt::Return(None)),
                            Type::Result(inner) if matches!(self.prune(&inner), Type::NoneT | Type::Unknown) => {
                                out.push(CStmt::Return(Some(CExpr::MkOk(Box::new(CExpr::Const(Value::None))))))
                            }
                            other => {
                                let shown = self.show(&other);
                                self.err("E0301", s.span, format!("`return` needs a value of type `{}`", shown));
                            }
                        }
                    }
                    Some(v) => {
                        let (ce, got) = self.expr(v, Some(&ret));
                        let fid = self.f.fid as usize;
                        let no_annotation = self.f.kind == CtxKind::Func && !self.sigs[fid].has_ret && !matches!(self.prune(&got), Type::NoneT | Type::Unknown | Type::Never);
                        if no_annotation {
                            let shown = self.show(&got);
                            let at = self.sigs[fid].ret_span;
                            let mut d = Diag::error("E0322", v.span, format!("this function returns a `{}` but declares no return type", shown));
                            if !self.resolve(&got).has_vars() {
                                d = d.fix(format!("declare `-> {}`", shown), at, format!(" -> {}", shown), true);
                            }
                            self.diags.push(d.help("add `-> T` after the parameter list"));
                            out.push(CStmt::Return(Some(ce)));
                        } else if self.f.kind == CtxKind::Init {
                            self.err("E0323", v.span, "module-level code cannot return a value");
                        } else {
                            let ce = self.coerce(ce, &got, &ret, v.span, "return value");
                            out.push(CStmt::Return(Some(ce)));
                        }
                    }
                }
                true
            }
            StmtKind::Break | StmtKind::Continue => {
                if self.f.loop_depth == 0 {
                    self.err("E0111", s.span, "`break`/`continue` outside of a loop");
                }
                out.push(if matches!(s.kind, StmtKind::Break) { CStmt::Break } else { CStmt::Continue });
                true
            }
            StmtKind::Assert { cond, msg } => {
                let (c, t_narrow, _) = self.cond(cond);
                let m = msg.as_ref().map(|m| {
                    let (ce, _) = self.expr(m, Some(&Type::Str));
                    ce
                });
                let src = self.sources.snippet(cond.span).to_string();
                out.push(CStmt::Assert(c, m, s.span, src));
                self.apply_narrows(&t_narrow);
                false
            }
            StmtKind::Match { subject, arms } => self.match_stmt(subject, arms, s.span, out),
            StmtKind::Del(target) => {
                match &target.kind {
                    ExprKind::Index(obj, key) => {
                        if let Some((place, ty)) = self.place(obj) {
                            let want = match self.prune(&ty) {
                                Type::Dict(k, _) => (*k).clone(),
                                Type::List(_) => Type::Int,
                                other => {
                                    let shown = self.show(&other);
                                    self.err("E0301", obj.span, format!("`del x[key]` needs a dict or list, found `{}`", shown));
                                    Type::Unknown
                                }
                            };
                            let (k, got) = self.expr(key, Some(&want));
                            let k = self.coerce(k, &got, &want, key.span, "key");
                            out.push(CStmt::Del(place, k, s.span));
                        }
                    }
                    _ => self.diags.push(Diag::error("E0110", target.span, "`del` only supports `del d[key]` and `del xs[i]`").help("variables are freed automatically")),
                }
                false
            }
            StmtKind::FuncDef(d) => {
                self.nested_def(d, out);
                false
            }
            StmtKind::ClassDef(_) | StmtKind::EnumDef(_) | StmtKind::InterfaceDef(_) | StmtKind::GoalDef(_) | StmtKind::TestDef(_) | StmtKind::Import(_) => {
                self.diags.push(Diag::error("E0112", s.span, "classes, enums, interfaces, goals, tests and imports must be declared at the top level of a file"));
                false
            }
        }
    }

    fn assign(&mut self, target: &ast::Expr, annot: Option<&ast::TypeExpr>, value: &ast::Expr, span: Span, out: &mut Vec<CStmt>) {
        match &target.kind {
            ExprKind::Name(name) => self.assign_name(name, target.span, annot, value, out),
            ExprKind::Tuple(items) | ExprKind::List(items) => {
                // Destructuring: evaluate once into a temp, then assign each element.
                let (ce, ty) = self.expr(value, None);
                let ty = self.prune(&ty);
                let elem_types: Vec<Type> = match &ty {
                    Type::Tuple(ts) if ts.len() == items.len() => ts.to_vec(),
                    Type::Tuple(ts) => {
                        self.err("E0315", span, format!("cannot unpack a tuple of {} values into {} targets", ts.len(), items.len()));
                        return;
                    }
                    Type::List(t) => vec![(**t).clone(); items.len()],
                    Type::Unknown => vec![Type::Unknown; items.len()],
                    other => {
                        let shown = self.show(&other);
                        self.err("E0315", value.span, format!("cannot unpack a value of type `{}`", shown));
                        return;
                    }
                };
                let tmp = self.f.alloc_slot();
                out.push(CStmt::Store(Root::Local(tmp), ce));
                if matches!(ty, Type::List(_)) {
                    // Length check at run time.
                    let len = CExpr::CallBuiltin(B::Len, vec![CExpr::Local(tmp)], span);
                    let ok = CExpr::Cmp(ast::CmpOp::Eq, Box::new(len), Box::new(CExpr::Const(Value::Int(items.len() as i64))));
                    out.push(CStmt::Assert(ok, Some(CExpr::Const(Value::str(format!("expected exactly {} values to unpack", items.len())))), span, "unpack".into()));
                }
                for (i, (item, ety)) in items.iter().zip(elem_types.iter()).enumerate() {
                    let elem = CExpr::Index(Box::new(CExpr::Local(tmp)), Box::new(CExpr::Const(Value::Int(i as i64))), span);
                    self.assign_value(item, elem, ety.clone(), item.span, out);
                }
            }
            ExprKind::Attr(..) | ExprKind::Index(..) => {
                let Some((place, pty)) = self.place(target) else {
                    let _ = self.expr(value, None);
                    return;
                };
                let (ce, got) = self.expr(value, Some(&pty));
                let ce = self.coerce(ce, &got, &pty, value.span, "assigned value");
                out.push(CStmt::StorePlace(place, ce, span));
            }
            _ => {
                self.diags.push(Diag::error("E0110", target.span, "cannot assign to this expression").help("assign to a variable, a field (`obj.x`) or an element (`xs[i]`, `d[key]`)"));
                let _ = self.expr(value, None);
            }
        }
    }

    /// A `mut` parameter of interface type stands for the caller's variable, which may be of one
    /// specific class: it can be changed through its methods but not replaced by another value.
    fn reject_iface_rebind(&mut self, name: &str, span: Span) -> bool {
        let Some(var) = self.f.vars.get(name).cloned() else { return false };
        if var.kind != VarKind::MutParam {
            return false;
        }
        let Type::Iface(iid) = self.prune(&var.ty) else { return false };
        let iname = self.meta.ifaces[iid as usize].name.clone();
        self.diags.push(
            Diag::error("E0411", span, format!("cannot replace `{}`: it is a `mut` parameter of interface type `{}`, and the caller's variable may be one specific class", name, iname))
                .help(format!("change it through its methods (the ones declared `mut self`), or return the new value instead: `-> {}`", iname)),
        );
        true
    }

    /// Assign an already-elaborated value to a target (used by destructuring).
    fn assign_value(&mut self, target: &ast::Expr, ce: CExpr, ty: Type, span: Span, out: &mut Vec<CStmt>) {
        match &target.kind {
            ExprKind::Name(name) if name == "_" => {}
            ExprKind::Name(name) if self.reject_iface_rebind(name, span) => {}
            ExprKind::Name(name) => {
                if let Some(var) = self.f.vars.get(name).cloned() {
                    if var.kind == VarKind::Capture {
                        self.err("E0406", span, format!("cannot assign to captured variable `{}`", name));
                        return;
                    }
                    match self.try_coerce(ce, &ty, &var.ty) {
                        Ok(ce) => {
                            out.push(Self::store(var.root, ce));
                            self.after_assign(name, &ty);
                        }
                        Err(ce) if matches!(var.root, Root::Global(_)) => {
                            let _ = ce;
                            self.mismatch(span, &ty, &var.ty, &format!("value assigned to module-level `{}`", name));
                        }
                        Err(ce) => {
                            // Different type: re-declare the name.
                            let root = self.declare_var(name, ty, VarKind::Local, span, None);
                            out.push(Self::store(root, ce));
                            self.mark_assigned(name);
                        }
                    }
                } else {
                    let root = self.declare_var(name, ty, VarKind::Local, span, None);
                    out.push(Self::store(root, ce));
                    self.mark_assigned(name);
                }
            }
            ExprKind::Tuple(items) => {
                let tys: Vec<Type> = match self.prune(&ty) {
                    Type::Tuple(ts) if ts.len() == items.len() => ts.to_vec(),
                    _ => {
                        self.err("E0315", span, "cannot unpack this value into a nested tuple");
                        return;
                    }
                };
                let tmp = self.f.alloc_slot();
                out.push(CStmt::Store(Root::Local(tmp), ce));
                for (i, (item, ety)) in items.iter().zip(tys.iter()).enumerate() {
                    let elem = CExpr::Index(Box::new(CExpr::Local(tmp)), Box::new(CExpr::Const(Value::Int(i as i64))), span);
                    self.assign_value(item, elem, ety.clone(), item.span, out);
                }
            }
            ExprKind::Attr(..) | ExprKind::Index(..) => {
                if let Some((place, pty)) = self.place(target) {
                    let ce = self.coerce(ce, &ty, &pty, span, "assigned value");
                    out.push(CStmt::StorePlace(place, ce, span));
                }
            }
            _ => self.err("E0110", span, "cannot assign to this expression"),
        }
    }

    /// Flow bookkeeping after `name = <value of type ty>`.
    fn after_assign(&mut self, name: &str, value_ty: &Type) {
        let Some(var) = self.f.vars.get(name).cloned() else { return };
        self.f.assigned[var.idx] = true;
        let declared = self.prune(&var.ty);
        let value_ty = self.prune(value_ty);
        self.f.narrowed[var.idx] = match (&declared, &value_ty) {
            (Type::Option(inner), v) if !matches!(v, Type::Option(_) | Type::NoneT | Type::Var(_) | Type::Unknown | Type::Never) => Some((**inner).clone()),
            _ => None,
        };
        // Rebinding a parameter or loop variable makes it an ordinary local copy.
        if matches!(var.kind, VarKind::Param | VarKind::LoopCopy) {
            if let Some(v) = self.f.vars.get_mut(name) {
                v.kind = VarKind::Local;
            }
        }
    }

    fn assign_name(&mut self, name: &str, name_span: Span, annot: Option<&ast::TypeExpr>, value: &ast::Expr, out: &mut Vec<CStmt>) {
        if name == "_" {
            let (ce, _) = self.expr(value, None);
            out.push(CStmt::Expr(ce));
            return;
        }
        if self.reject_iface_rebind(name, name_span) {
            let _ = self.expr(value, None);
            return;
        }
        if let Some(var) = self.f.vars.get(name).cloned() {
            if var.kind == VarKind::Capture {
                self.diags.push(
                    Diag::error("E0406", name_span, format!("cannot assign to `{}`: closures capture variables by value", name))
                        .help("return the new value from the function, or pass the state as a `mut` parameter"),
                );
                let _ = self.expr(value, None);
                return;
            }
            if matches!(var.kind, VarKind::SelfParam | VarKind::MutSelf) {
                self.err("E0407", name_span, "cannot rebind `self`");
            }
            let is_global = matches!(var.root, Root::Global(_));
            let same_annot = match annot {
                Some(a) => {
                    let t = self.resolve_type(a);
                    self.unify(&t, &var.ty)
                }
                None => true,
            };
            if same_annot {
                // Try the existing variable first. If the new value has a different type, the name is
                // re-declared from here on (like `data = read(); data = parse(data)` in Python).
                let checkpoint = self.diags.len();
                let (ce, got) = self.expr(value, Some(&var.ty));
                let clean = self.diags.len() == checkpoint;
                match self.try_coerce(ce, &got, &var.ty) {
                    Ok(ce) if clean || is_global => {
                        out.push(Self::store(var.root, ce));
                        self.after_assign(name, &got);
                        return;
                    }
                    Ok(_) => {}
                    Err(_) if is_global => {
                        self.mismatch(value.span, &got, &var.ty, &format!("value assigned to module-level `{}`", name));
                        return;
                    }
                    Err(_) => {}
                }
                self.diags.truncate(checkpoint);
            } else if is_global {
                let shown = self.show(&var.ty);
                self.err("E0308", name_span, format!("module-level `{}` was already declared with type `{}`", name, shown));
                let _ = self.expr(value, None);
                return;
            }
            // Fall through: declare a new variable that shadows the old one.
        }
        // New variable.
        if self.f.kind != CtxKind::Init && self.f.globals_read.contains(name) {
            self.diags.push(
                Diag::error("E0404", name_span, format!("`{}` is a module-level variable that this function read above; functions cannot rebind module-level variables", name))
                    .help("use a different local name, or return the new value and assign it at the top level"),
            );
        }
        let (ce, ty) = match annot {
            Some(a) => {
                let t = self.resolve_type(a);
                let (ce, got) = self.expr(value, Some(&t));
                let ce = self.coerce(ce, &got, &t, value.span, &format!("value assigned to `{}`", name));
                (ce, t)
            }
            None => {
                let (ce, got) = self.expr(value, None);
                let got = self.prune(&got);
                let ty = match got {
                    // `x = None` : the type is completed by a later assignment.
                    Type::NoneT => Type::Option(std::sync::Arc::new(self.fresh())),
                    Type::Never => self.fresh(),
                    other => other,
                };
                (ce, ty)
            }
        };
        let root = self.declare_var(name, ty.clone(), VarKind::Local, name_span, None);
        out.push(Self::store(root, ce));
        self.mark_assigned(name);
    }

    fn aug_assign(&mut self, target: &ast::Expr, op: ast::BinOp, value: &ast::Expr, span: Span, out: &mut Vec<CStmt>) {
        match &target.kind {
            ExprKind::Name(name) => {
                let Some(var) = self.f.resolve(name) else {
                    // Reading reports the undefined name.
                    let _ = self.expr(target, None);
                    let _ = self.expr(value, None);
                    return;
                };
                if var.kind == VarKind::Capture {
                    self.diags.push(Diag::error("E0406", target.span, format!("cannot assign to `{}`: closures capture variables by value", name)));
                    return;
                }
                let (cur, cur_ty) = self.expr(target, None);
                // `xs += [...]` extends in place.
                if op == ast::BinOp::Add && matches!(self.prune(&cur_ty), Type::List(_)) {
                    if let Some((place, pty)) = self.place(target) {
                        let (v, got) = self.expr(value, Some(&pty));
                        let v = self.coerce(v, &got, &pty, value.span, "right-hand side of `+=`");
                        out.push(CStmt::Expr(CExpr::CallBuiltinMut(B::ListExtend, place, vec![v], span)));
                    }
                    return;
                }
                let (rhs, rhs_ty) = self.expr(value, None);
                let (res, res_ty) = self.binary_typed(op, cur, cur_ty, rhs, rhs_ty, span, target.span, value.span);
                let declared = var.ty.clone();
                let res = match self.try_coerce(res, &res_ty, &declared) {
                    Ok(c) => c,
                    Err(c) => {
                        let (a, b) = (self.show(&declared), self.show(&res_ty));
                        let mut d = Diag::error("E0301", span, format!("`{}` is `{}` but `{}=` produces `{}`", name, a, op.symbol(), b));
                        if op == ast::BinOp::Div {
                            d = d.help("`/` always produces a float; use `//=` for integer division");
                        }
                        self.diags.push(d);
                        c
                    }
                };
                out.push(Self::store(var.root, res));
                self.after_assign(name, &res_ty);
            }
            ExprKind::Attr(..) | ExprKind::Index(..) => {
                let Some((mut place, pty)) = self.place(target) else {
                    let _ = self.expr(value, None);
                    return;
                };
                // Evaluate index expressions once.
                for step in place.path.iter_mut() {
                    if let Step::Index(idx, _) = step {
                        if !matches!(idx, CExpr::Const(_) | CExpr::Local(_)) {
                            let tmp = self.f.alloc_slot();
                            let e = std::mem::replace(idx, CExpr::Local(tmp));
                            out.push(CStmt::Store(Root::Local(tmp), e));
                        }
                    }
                }
                if op == ast::BinOp::Add && matches!(self.prune(&pty), Type::List(_)) {
                    let (v, got) = self.expr(value, Some(&pty));
                    let v = self.coerce(v, &got, &pty, value.span, "right-hand side of `+=`");
                    out.push(CStmt::Expr(CExpr::CallBuiltinMut(B::ListExtend, place, vec![v], span)));
                    return;
                }
                let cur = Self::place_read(&place);
                let (rhs, rhs_ty) = self.expr(value, None);
                let (res, res_ty) = self.binary_typed(op, cur, pty.clone(), rhs, rhs_ty, span, target.span, value.span);
                let res = self.coerce(res, &res_ty, &pty, span, "result of the update");
                out.push(CStmt::StorePlace(place, res, span));
            }
            _ => self.err("E0110", target.span, "cannot assign to this expression"),
        }
    }

    pub fn place_read(place: &Place) -> CExpr {
        let mut e = match place.root {
            Root::Local(s) => CExpr::Local(s),
            Root::Global(g) => CExpr::Global(g),
        };
        for step in &place.path {
            e = match step {
                Step::Field(i) => CExpr::Field(Box::new(e), *i),
                Step::Index(idx, sp) => CExpr::Index(Box::new(e), Box::new(idx.clone()), *sp),
            };
        }
        e
    }

    /// Resolve an expression to an assignable location, enforcing the
    /// mutation rules of value semantics. Returns the place and its type.
    pub fn place(&mut self, e: &ast::Expr) -> Option<(Place, Type)> {
        match &e.kind {
            ExprKind::Name(name) => {
                let Some(var) = self.f.resolve(name) else {
                    if let Some(Item::Global(_)) = self.lookup_item(name) {
                        self.diags.push(
                            Diag::error("E0403", e.span, format!("cannot modify module-level variable `{}` from inside a function", name))
                                .help("pass it as a `mut` parameter, or return the new value and assign it at the top level"),
                        );
                    } else {
                        let _ = self.expr(e, None);
                    }
                    return None;
                };
                if !self.f.assigned[var.idx] {
                    self.err("E0202", e.span, format!("`{}` may not have a value yet", name));
                }
                match var.kind {
                    VarKind::Param => {
                        let mut d = Diag::error("E0401", e.span, format!("cannot modify parameter `{}`: arguments are passed by value", name))
                            .help(format!("declare it `mut {}: ...` to update the caller's value, or copy it to a new local first", name));
                        if let Some(sp) = var.mut_fix {
                            d = d.fix(format!("make `{}` a `mut` parameter", name), sp, "mut ", true);
                        }
                        self.diags.push(d);
                    }
                    VarKind::SelfParam => {
                        let mut d = Diag::error("E0401", e.span, "cannot modify `self` in a method that takes plain `self`").help("declare the method with `mut self` to change the object");
                        if let Some(sp) = var.mut_fix {
                            d = d.fix("use `mut self`", sp, "mut ", true);
                        }
                        self.diags.push(d);
                    }
                    VarKind::LoopCopy => {
                        let mut d = Diag::error("E0402", e.span, format!("`{}` is a copy of the loop element, so this change would be lost", name))
                            .help("iterate with `for x in mut xs:` to modify the elements in place");
                        if let Some(sp) = var.mut_fix {
                            d = d.fix("iterate in place", sp, "mut ", true);
                        }
                        self.diags.push(d);
                    }
                    VarKind::Capture => {
                        self.diags.push(
                            Diag::error("E0406", e.span, format!("cannot modify `{}`: closures capture variables by value", name))
                                .help("return the new value, or pass the state as a `mut` parameter"),
                        );
                    }
                    _ => {}
                }
                let ty = self.f.narrowed[var.idx].clone().unwrap_or(var.ty.clone());
                Some((Place { root: var.root, path: Vec::new() }, ty))
            }
            ExprKind::Attr(obj, field) => {
                let (mut place, oty) = self.place(obj)?;
                match self.prune(&oty) {
                    Type::Class(cid, targs) => {
                        let info = &self.meta.classes[cid as usize];
                        match info.field_index(&field.name) {
                            Some(i) => {
                                let fty = info.fields[i].ty.subst(&targs);
                                place.path.push(Step::Field(i as u32));
                                Some((place, fty))
                            }
                            None => {
                                let names: Vec<String> = info.fields.iter().map(|f| f.name.clone()).collect();
                                let cname = info.name.clone();
                                let mut d = Diag::error("E0206", field.span, format!("`{}` has no field `{}`", cname, field.name));
                                if let Some(s) = closest(&field.name, names.iter().map(|s| s.as_str())) {
                                    d = d.fix(format!("did you mean `{}`?", s), field.span, s, false);
                                } else {
                                    d = d.help(format!("fields must be declared in the class body: `{}: T`", field.name));
                                }
                                self.diags.push(d);
                                None
                            }
                        }
                    }
                    Type::Unknown => None,
                    Type::Option(_) => {
                        self.diags.push(Diag::error("E0314", obj.span, "this value may be `None`; cannot assign to its field").help("test it first: `if x is not None:`"));
                        None
                    }
                    other => {
                        let shown = self.show(&other);
                        self.err("E0206", field.span, format!("cannot assign to field `{}` of a `{}`", field.name, shown));
                        None
                    }
                }
            }
            ExprKind::Index(obj, idx) => {
                let (mut place, oty) = self.place(obj)?;
                match self.prune(&oty) {
                    Type::List(elem) => {
                        let (i, got) = self.expr(idx, Some(&Type::Int));
                        let i = self.coerce(i, &got, &Type::Int, idx.span, "list index");
                        place.path.push(Step::Index(i, e.span));
                        Some((place, (*elem).clone()))
                    }
                    Type::Dict(k, v) => {
                        let (i, got) = self.expr(idx, Some(&k));
                        let i = self.coerce(i, &got, &k, idx.span, "dict key");
                        place.path.push(Step::Index(i, e.span));
                        Some((place, (*v).clone()))
                    }
                    Type::Unknown => None,
                    Type::Str => {
                        self.diags.push(Diag::error("E0408", e.span, "strings are immutable").help("build a new string, e.g. `s[:i] + c + s[i + 1:]`"));
                        None
                    }
                    Type::Tuple(_) => {
                        self.diags.push(Diag::error("E0408", e.span, "tuples are immutable").help("build a new tuple, or use a list or a class"));
                        None
                    }
                    other => {
                        let shown = self.show(&other);
                        self.err("E0301", obj.span, format!("cannot assign to an element of a `{}`", shown));
                        None
                    }
                }
            }
            _ => {
                self.diags.push(Diag::error("E0110", e.span, "this expression is not a variable, field or element that can be modified").help("store the value in a variable first"));
                None
            }
        }
    }

    /// Type of the elements produced by iterating a value of type `t`.
    pub fn iter_elem(&mut self, t: &Type, span: Span) -> Type {
        match self.prune(t) {
            Type::List(x) | Type::Set(x) => (*x).clone(),
            Type::Str => Type::Str,
            Type::Dict(k, _) => (*k).clone(),
            Type::Json => Type::Json,
            Type::Unknown => Type::Unknown,
            Type::Var(_) => {
                let elem = self.fresh();
                let list = Type::list(elem.clone());
                self.unify(t, &list);
                elem
            }
            Type::Option(_) => {
                self.diags.push(Diag::error("E0314", span, "this value may be `None`; cannot iterate over it").help("test it first (`if xs is not None:`) or use `.unwrap_or([])`"));
                Type::Unknown
            }
            Type::Result(_) => {
                self.diags.push(Diag::error("E0301", span, "cannot iterate over a `Result`").help("unwrap it first with `?`"));
                Type::Unknown
            }
            Type::Int => {
                self.diags.push(Diag::error("E0301", span, "cannot iterate over an `int`").help("use `range(n)`").fix_edits("wrap in `range(...)`", vec![Edit { span: span.start(), text: "range(".into() }, Edit { span: span.end(), text: ")".into() }], true));
                Type::Unknown
            }
            other => {
                let shown = self.show(&other);
                self.err("E0301", span, format!("cannot iterate over a `{}`", shown));
                Type::Unknown
            }
        }
    }

    /// Bind a loop/comprehension target (`x`, `a, b`, `(a, (b, c))`) to fresh or existing variables.
    pub fn bind_target(&mut self, target: &ast::Expr, ty: &Type, kind: VarKind, mut_fix: Option<Span>, fresh_scope: bool) -> CPat {
        match &target.kind {
            ExprKind::Name(name) if name == "_" => CPat::Wild,
            ExprKind::Name(name) if !fresh_scope && self.reject_iface_rebind(name, target.span) => CPat::Wild,
            ExprKind::Name(name) => {
                if !fresh_scope {
                    if let Some(var) = self.f.vars.get(name).cloned() {
                        if var.kind != VarKind::Capture && self.unify(&var.ty, ty) {
                            let idx = var.idx;
                            self.f.assigned[idx] = true;
                            self.f.narrowed[idx] = None;
                            if let Some(v) = self.f.vars.get_mut(name) {
                                v.kind = kind;
                                v.mut_fix = mut_fix;
                            }
                            return CPat::Bind(var.root);
                        }
                        if matches!(var.root, Root::Global(_)) {
                            let shown = self.show(&var.ty);
                            let found = self.show(ty);
                            self.err("E0308", target.span, format!("module-level `{}` already has type `{}`, but this loop yields `{}`", name, shown, found));
                            return CPat::Wild;
                        }
                        // Different type: the name is re-declared for this loop.
                    }
                }
                let root = self.declare_var(name, ty.clone(), kind, target.span, mut_fix);
                self.mark_assigned(name);
                CPat::Bind(root)
            }
            ExprKind::Tuple(items) | ExprKind::List(items) => match self.prune(ty) {
                Type::Tuple(ts) if ts.len() == items.len() => {
                    let pats = items.iter().zip(ts.iter()).map(|(it, t)| self.bind_target(it, t, kind, None, fresh_scope)).collect();
                    CPat::Tuple(pats)
                }
                Type::Unknown => {
                    let pats = items.iter().map(|it| self.bind_target(it, &Type::Unknown, kind, None, fresh_scope)).collect();
                    CPat::Tuple(pats)
                }
                other => {
                    let shown = self.show(&other);
                    self.diags.push(
                        Diag::error("E0315", target.span, format!("cannot unpack `{}` into {} names", shown, items.len()))
                            .help("to loop over a dict's keys and values use `for k, v in d.items():`; with an index use `for i, x in enumerate(xs):`"),
                    );
                    for it in items {
                        self.bind_target(it, &Type::Unknown, kind, None, fresh_scope);
                    }
                    CPat::Wild
                }
            },
            _ => {
                self.err("E0110", target.span, "loop targets must be simple names");
                CPat::Wild
            }
        }
    }

    fn for_loop(&mut self, target: &ast::Expr, iter: &ast::Expr, iter_mut: bool, body: &[ast::Stmt], span: Span, out: &mut Vec<CStmt>) {
        let mut touched = HashSet::new();
        assigned_names(body, &mut touched);
        target_names(target, &mut touched);
        self.drop_narrows_for(&touched);
        // for i in range(...)
        if let ExprKind::Call { func, args } = &iter.kind {
            if matches!(&func.kind, ExprKind::Name(n) if n == "range") && self.f.vars.get("range").is_none() && !iter_mut && (1..=3).contains(&args.len()) && args.iter().all(|a| a.name.is_none()) {
                let mut parts = Vec::new();
                for a in args {
                    let (ce, got) = self.expr(&a.value, Some(&Type::Int));
                    parts.push(self.coerce(ce, &got, &Type::Int, a.value.span, "range bound"));
                }
                let (start, stop, step) = match parts.len() {
                    1 => (CExpr::Const(Value::Int(0)), parts.remove(0), CExpr::Const(Value::Int(1))),
                    2 => {
                        let b = parts.remove(1);
                        (parts.remove(0), b, CExpr::Const(Value::Int(1)))
                    }
                    _ => {
                        let c = parts.remove(2);
                        let b = parts.remove(1);
                        (parts.remove(0), b, c)
                    }
                };
                let pat = self.bind_target(target, &Type::Int, VarKind::Local, None, false);
                let var = match pat {
                    CPat::Bind(r) => r,
                    _ => Root::Local(self.f.alloc_slot()),
                };
                let before = self.flow_save();
                self.f.loop_depth += 1;
                let (b, _) = self.block(body);
                self.f.loop_depth -= 1;
                self.flow_restore(&before);
                out.push(CStmt::ForRange { var, start, stop, step, body: b, span });
                return;
            }
        }
        if iter_mut {
            let Some((place, pty)) = self.place(iter) else { return };
            let elem = match self.prune(&pty) {
                Type::List(x) => (*x).clone(),
                Type::Unknown => Type::Unknown,
                other => {
                    let shown = self.show(&other);
                    self.diags.push(Diag::error("E0409", iter.span, format!("`for x in mut ...` needs a list variable, found `{}`", shown)).help("for a dict, loop over `d.keys()` and assign `d[k] = ...`"));
                    Type::Unknown
                }
            };
            let pat = self.bind_target(target, &elem, VarKind::Local, None, false);
            let var = match pat {
                CPat::Bind(r) => r,
                _ => {
                    self.err("E0409", target.span, "`for x in mut xs:` needs a single loop variable");
                    Root::Local(self.f.alloc_slot())
                }
            };
            let before = self.flow_save();
            self.f.loop_depth += 1;
            let (b, _) = self.block(body);
            self.f.loop_depth -= 1;
            self.flow_restore(&before);
            out.push(CStmt::ForEachMut { var, place, body: b, span });
            return;
        }
        let (it, ity) = self.expr(iter, None);
        let elem = self.iter_elem(&ity, iter.span);
        let mut_fix = if is_place_like(iter) { Some(iter.span.start()) } else { None };
        let pat = self.bind_target(target, &elem, VarKind::LoopCopy, mut_fix, false);
        let before = self.flow_save();
        self.f.loop_depth += 1;
        let (b, _) = self.block(body);
        self.f.loop_depth -= 1;
        self.flow_restore(&before);
        // The loop variable stays usable after the loop (Python semantics) only inside the body.
        out.push(CStmt::ForEach { pat, iter: it, body: b, span });
    }

    fn nested_def(&mut self, d: &Rc<ast::FuncDef>, out: &mut Vec<CStmt>) {
        let m = self.f.module;
        let mut sig = self.make_sig_nested(d, m);
        sig.is_root = true;
        let param_tys: Vec<Type> = sig.params.iter().map(|p| p.ty.clone()).collect();
        let fn_ty = Type::func(param_tys, sig.ret.clone());
        if sig.params.iter().any(|p| p.is_mut || p.default_ast.is_some()) {
            self.err("E0113", d.name.span, "nested functions cannot have `mut` parameters or default values; define it at the top level");
        }
        let fid = self.new_fn(sig.clone());
        let ctx = FnCtx::new(fid, CtxKind::Func, m, sig.ret.clone());
        let parent = std::mem::replace(&mut self.f, ctx);
        self.f.tparams = parent.tparams.clone();
        self.f.parent = Some(Box::new(parent));
        for p in &sig.params {
            self.declare_var(&p.name, p.ty.clone(), VarKind::Param, p.span, Some(p.span.start()));
            self.mark_assigned(&p.name);
        }
        let (mut body, diverges) = self.block(&d.body);
        if !diverges {
            self.implicit_return(&mut body, d.name.span, &d.name.name);
        }
        self.finish_ctx(fid, body);
        let f = &mut self.fns[fid as usize];
        f.params = sig.params.iter().map(|p| ParamInfo { name: p.name.clone(), ty: p.ty.clone(), is_mut: false }).collect();
        f.ret = sig.ret.clone();
        let done = std::mem::replace(&mut self.f, FnCtx::new(0, CtxKind::Const, m, Type::NoneT));
        let captures: Vec<CExpr> = done.captures.iter().map(|(_, e)| e.clone()).collect();
        self.f = *done.parent.unwrap();
        // The enclosing function is charged with the closure's effects.
        self.add_callee(fid);
        let ce = CExpr::Closure(fid, captures);
        if let Some(var) = self.f.vars.get(&d.name.name).cloned() {
            let ce = self.coerce(ce, &fn_ty, &var.ty, d.name.span, "function value");
            out.push(Self::store(var.root, ce));
            self.after_assign(&d.name.name, &fn_ty);
        } else {
            let root = self.declare_var(&d.name.name, fn_ty, VarKind::Local, d.name.span, None);
            out.push(Self::store(root, ce));
            self.mark_assigned(&d.name.name);
        }
    }

    fn make_sig_nested(&mut self, d: &Rc<ast::FuncDef>, m: usize) -> FnSig {
        // Resolve types in the current context (type parameters of the enclosing function stay visible).
        let mut sig = self.blank_sig(&d.name.name, m, d.name.span);
        sig.def = Some(d.clone());
        for p in &d.params {
            let ty = match &p.ty {
                Some(t) => self.resolve_type(t),
                None => {
                    self.diags.push(Diag::error("E0302", p.name.span, format!("parameter `{}` needs a type annotation", p.name.name)));
                    Type::Unknown
                }
            };
            sig.params.push(SigParam { name: p.name.name.clone(), ty, default: None, default_ast: p.default.clone(), is_mut: p.is_mut, span: p.name.span });
        }
        sig.ret = match &d.ret {
            Some(t) => {
                sig.has_ret = true;
                self.resolve_type(t)
            }
            None => Type::NoneT,
        };
        sig
    }

    // -------------------------------------------------------------- match

    fn match_stmt(&mut self, subject: &ast::Expr, arms: &[ast::MatchArm], span: Span, out: &mut Vec<CStmt>) -> bool {
        let (subj, sty) = self.expr(subject, None);
        let sty = self.prune(&sty);
        let before = self.flow_save();
        let mut merged: Option<(Vec<bool>, Vec<Option<Type>>)> = None;
        let mut carms = Vec::new();
        let mut all_diverge = true;
        let mut covered: HashSet<String> = HashSet::new();
        let mut catch_all = false;
        for arm in arms {
            self.flow_restore(&before);
            let pat = self.pattern(&arm.pattern, &sty, arm.guard.is_none(), &mut covered, &mut catch_all);
            let guard = arm.guard.as_ref().map(|g| {
                let (c, t, _) = self.cond(g);
                self.apply_narrows(&t);
                c
            });
            let (body, div) = self.block(&arm.body);
            if !div {
                all_diverge = false;
                let now = self.flow_save();
                merged = Some(match merged {
                    None => now,
                    Some(prev) => {
                        self.flow_merge(&prev, &now);
                        self.flow_save()
                    }
                });
            }
            carms.push(Arm { pat, guard, body });
        }
        // Exhaustiveness.
        if !catch_all {
            let missing: Vec<String> = match &sty {
                Type::Enum(eid, _) => self.meta.enums[*eid as usize].variants.iter().map(|v| v.name.clone()).filter(|n| !covered.contains(n)).collect(),
                Type::Result(_) => ["Ok", "Err"].iter().map(|s| s.to_string()).filter(|n| !covered.contains(n)).collect(),
                Type::Option(_) => {
                    let mut m = Vec::new();
                    if !covered.contains("None") {
                        m.push("None".to_string());
                    }
                    if !covered.contains("<some>") {
                        m.push("a value (bind it with `case x:`)".to_string());
                    }
                    m
                }
                Type::Bool => ["True", "False"].iter().map(|s| s.to_string()).filter(|n| !covered.contains(n)).collect(),
                Type::Unknown => Vec::new(),
                _ => vec!["_".to_string()],
            };
            if !missing.is_empty() {
                let what = if missing == ["_"] { "add a final `case _:` arm".to_string() } else { format!("missing: {}", missing.join(", ")) };
                self.diags.push(Diag::error("E0340", subject.span, "`match` does not cover every case").help(format!("{}; Iris requires matches to be exhaustive", what)));
            }
        }
        match merged {
            Some(state) => self.flow_restore(&state),
            None => self.flow_restore(&before),
        }
        out.push(CStmt::Match(subj, carms, span));
        all_diverge && !arms.is_empty()
    }

    fn pattern(&mut self, p: &ast::Pattern, ty: &Type, top_unguarded: bool, covered: &mut HashSet<String>, catch_all: &mut bool) -> CPat {
        let ty = self.prune(ty);
        match &p.kind {
            ast::PatKind::Wildcard => {
                if top_unguarded {
                    *catch_all = true;
                }
                CPat::Wild
            }
            ast::PatKind::None => {
                if !matches!(ty, Type::Option(_) | Type::NoneT | Type::Unknown | Type::Json) {
                    let shown = self.show(&ty);
                    self.err("E0341", p.span, format!("a `{}` is never `None`", shown));
                }
                if top_unguarded {
                    covered.insert("None".into());
                }
                CPat::IsNone
            }
            ast::PatKind::Lit(e) => {
                let (ce, got) = self.expr(e, Some(&ty));
                let ce = match self.try_coerce(ce, &got, &ty) {
                    Ok(c) => c,
                    Err(c) => {
                        self.mismatch(e.span, &got, &ty, "pattern");
                        c
                    }
                };
                match ce {
                    CExpr::Const(v) => {
                        if top_unguarded {
                            if let Value::Bool(b) = &v {
                                covered.insert(if *b { "True".into() } else { "False".into() });
                            }
                        }
                        CPat::Lit(v)
                    }
                    CExpr::Neg(inner, _) => match *inner {
                        CExpr::Const(Value::Int(i)) => CPat::Lit(Value::Int(-i)),
                        CExpr::Const(Value::Float(f)) => CPat::Lit(Value::Float(-f)),
                        _ => CPat::Wild,
                    },
                    _ => {
                        self.err("E0341", e.span, "patterns must be literal values");
                        CPat::Wild
                    }
                }
            }
            ast::PatKind::Name(id) => {
                // A bare name is a variant of the subject's enum if one exists with that name; otherwise it binds.
                if let Type::Enum(eid, _) = &ty {
                    if let Some(vi) = self.meta.enums[*eid as usize].variant_index(&id.name) {
                        if !self.meta.enums[*eid as usize].variants[vi].fields.is_empty() {
                            self.diags.push(Diag::error("E0341", p.span, format!("variant `{}` carries data: write `case {}(...)`", id.name, id.name)));
                        }
                        if top_unguarded {
                            covered.insert(id.name.clone());
                        }
                        return CPat::Variant(vi as u32, Vec::new());
                    }
                    if id.name.chars().next().map(|c| c.is_uppercase()).unwrap_or(false) {
                        let info = &self.meta.enums[*eid as usize];
                        let names: Vec<String> = info.variants.iter().map(|v| v.name.clone()).collect();
                        let mut d = Diag::error("E0341", p.span, format!("`{}` is not a variant of `{}`", id.name, info.name)).help(format!("variants: {}; a lowercase name would bind the value instead", names.join(", ")));
                        if let Some(s) = closest(&id.name, names.iter().map(|s| s.as_str())) {
                            d = d.fix(format!("did you mean `{}`?", s), p.span, s, false);
                        }
                        self.diags.push(d);
                        return CPat::Wild;
                    }
                }
                match &ty {
                    Type::Option(inner) => {
                        // On an optional subject a name matches (and binds) only a present value.
                        if top_unguarded {
                            covered.insert("<some>".into());
                            if covered.contains("None") {
                                *catch_all = true;
                            }
                        }
                        let inner = (**inner).clone();
                        match self.bind_pattern_var(id, &inner) {
                            CPat::Bind(root) => CPat::BindSome(root),
                            other => other,
                        }
                    }
                    other => {
                        if top_unguarded {
                            *catch_all = true;
                        }
                        let other = other.clone();
                        self.bind_pattern_var(id, &other)
                    }
                }
            }
            ast::PatKind::Ctor { path, args, has_parens } => {
                let last = &path[path.len() - 1];
                match (&ty, last.name.as_str()) {
                    (Type::Result(inner), "Ok") | (Type::Result(inner), "Err") => {
                        let is_ok = last.name == "Ok";
                        let payload = if is_ok { (**inner).clone() } else { Type::class(self.error_class) };
                        if args.len() != 1 {
                            self.err("E0341", p.span, format!("`{}` takes exactly one sub-pattern", last.name));
                            return CPat::Wild;
                        }
                        let mut sub_cov = HashSet::new();
                        let mut sub_all = false;
                        let sub = self.pattern(&args[0].1, &payload, true, &mut sub_cov, &mut sub_all);
                        if top_unguarded && (sub_all || matches!(sub, CPat::Bind(_) | CPat::Wild)) {
                            covered.insert(last.name.clone());
                        }
                        if is_ok {
                            CPat::Ok(Box::new(sub))
                        } else {
                            CPat::Err(Box::new(sub))
                        }
                    }
                    (Type::Option(inner), "Some") => {
                        if args.len() != 1 {
                            self.err("E0341", p.span, "`Some` takes exactly one sub-pattern");
                            return CPat::Wild;
                        }
                        let inner = (**inner).clone();
                        let mut sub_cov = HashSet::new();
                        let mut sub_all = false;
                        let sub = self.pattern(&args[0].1, &inner, true, &mut sub_cov, &mut sub_all);
                        if top_unguarded && sub_all {
                            covered.insert("<some>".into());
                            if covered.contains("None") {
                                *catch_all = true;
                            }
                        }
                        sub
                    }
                    (Type::Enum(eid, targs), vname) => {
                        let eid = *eid;
                        let targs = targs.clone();
                        let info = self.meta.enums[eid as usize].clone();
                        if path.len() == 2 && path[0].name != info.name {
                            self.err("E0341", path[0].span, format!("expected a variant of `{}`", info.name));
                        }
                        let Some(vi) = info.variant_index(vname) else {
                            let names: Vec<&str> = info.variants.iter().map(|v| v.name.as_str()).collect();
                            let mut d = Diag::error("E0341", last.span, format!("`{}` has no variant `{}`", info.name, vname)).help(format!("variants: {}", names.join(", ")));
                            if let Some(s) = closest(vname, names.iter().copied()) {
                                d = d.fix(format!("did you mean `{}`?", s), last.span, s, false);
                            }
                            self.diags.push(d);
                            return CPat::Wild;
                        };
                        let fields = info.variants[vi].fields.clone();
                        if *has_parens && args.len() != fields.len() || (!*has_parens && !fields.is_empty()) {
                            self.diags.push(Diag::error("E0341", p.span, format!("variant `{}` has {} field(s): write `case {}({})`", vname, fields.len(), vname, fields.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", "))));
                            return CPat::Wild;
                        }
                        let mut subs: Vec<CPat> = vec![CPat::Wild; fields.len()];
                        let mut irrefutable = true;
                        for (i, (key, sub)) in args.iter().enumerate() {
                            let fi = match key {
                                Some(k) => match fields.iter().position(|(n, _)| n == &k.name) {
                                    Some(fi) => fi,
                                    None => {
                                        self.err("E0341", k.span, format!("variant `{}` has no field `{}`", vname, k.name));
                                        continue;
                                    }
                                },
                                None => i,
                            };
                            let mut sub_cov = HashSet::new();
                            let mut sub_all = false;
                            let fty = fields[fi].1.subst(&targs);
                            let cp = self.pattern(sub, &fty, true, &mut sub_cov, &mut sub_all);
                            if !sub_all {
                                irrefutable = false;
                            }
                            subs[fi] = cp;
                        }
                        if top_unguarded && irrefutable {
                            covered.insert(vname.to_string());
                        }
                        CPat::Variant(vi as u32, subs)
                    }
                    (Type::Unknown, _) => {
                        for (_, sub) in args {
                            let mut c = HashSet::new();
                            let mut a = false;
                            self.pattern(sub, &Type::Unknown, false, &mut c, &mut a);
                        }
                        CPat::Wild
                    }
                    _ => {
                        let shown = self.show(&ty);
                        let help = match &ty {
                            Type::Iface(_) => "a value of an interface type is used through its methods; there is nothing to take apart. For a closed set of alternatives declare an `enum` and `match` on it",
                            _ => "constructor patterns work on enums, `Result` (`Ok(v)`/`Err(e)`) and optionals (`None` / a name)",
                        };
                        self.diags.push(Diag::error("E0341", p.span, format!("pattern `{}` does not apply to a value of type `{}`", last.name, shown)).help(help));
                        CPat::Wild
                    }
                }
            }
            ast::PatKind::Tuple(items) => match &ty {
                Type::Tuple(ts) if ts.len() == items.len() => {
                    let mut all = true;
                    let mut pats = Vec::new();
                    for (it, t) in items.iter().zip(ts.iter()) {
                        let mut c = HashSet::new();
                        let mut a = false;
                        pats.push(self.pattern(it, t, true, &mut c, &mut a));
                        if !a {
                            all = false;
                        }
                    }
                    if top_unguarded && all {
                        *catch_all = true;
                    }
                    CPat::Tuple(pats)
                }
                Type::Unknown => CPat::Wild,
                other => {
                    let shown = self.show(&other);
                    self.err("E0341", p.span, format!("a tuple pattern of {} elements does not match `{}`", items.len(), shown));
                    CPat::Wild
                }
            },
            ast::PatKind::Or(alts) => {
                let mut pats = Vec::new();
                for a in alts {
                    let before = self.f.vars.len();
                    let cp = self.pattern(a, &ty, top_unguarded, covered, catch_all);
                    if self.f.vars.len() != before {
                        self.err("E0341", a.span, "alternatives in an `|` pattern cannot bind variables");
                    }
                    pats.push(cp);
                }
                CPat::Or(pats)
            }
        }
    }

    fn bind_pattern_var(&mut self, id: &ast::Ident, ty: &Type) -> CPat {
        if self.reject_iface_rebind(&id.name, id.span) {
            return CPat::Wild;
        }
        if let Some(var) = self.f.vars.get(&id.name).cloned() {
            if var.kind != VarKind::Capture && self.unify(&var.ty, ty) {
                self.f.assigned[var.idx] = true;
                self.f.narrowed[var.idx] = None;
                if let Some(v) = self.f.vars.get_mut(&id.name) {
                    v.kind = VarKind::Local;
                }
                return CPat::Bind(var.root);
            }
            if matches!(var.root, Root::Global(_)) {
                let (a, b) = (self.show(&var.ty), self.show(ty));
                self.err("E0308", id.span, format!("module-level `{}` already has type `{}`, but this pattern binds a `{}`", id.name, a, b));
                return CPat::Wild;
            }
            // Different type: the name is re-declared by this pattern.
        }
        let root = self.declare_var(&id.name, ty.clone(), VarKind::Local, id.span, None);
        self.mark_assigned(&id.name);
        CPat::Bind(root)
    }
}

/// The value of an expression made only of literals (`[]`, `{"a": 1}`, `Point(0.0, 0.0)`), if it is one.
pub fn const_value(ce: &CExpr) -> Option<Value> {
    let all = |items: &[CExpr]| -> Option<Vec<Value>> { items.iter().map(const_value).collect() };
    match ce {
        CExpr::Const(v) => Some(v.clone()),
        CExpr::List(items) => all(items).map(Value::list),
        CExpr::Tuple(items) => all(items).map(Value::tuple),
        CExpr::Set(items) => all(items).map(|vs| Value::set(crate::value::Dict::from_keys(vs))),
        CExpr::Dict(pairs) => {
            let mut out = Vec::new();
            for (k, v) in pairs {
                out.push((const_value(k)?, const_value(v)?));
            }
            Some(Value::dict(crate::value::Dict::from_pairs(out)))
        }
        CExpr::New(cid, fields) => all(fields).map(|vs| Value::obj(*cid, vs)),
        CExpr::Variant(eid, vi, fields) => all(fields).map(|vs| Value::Enum(std::sync::Arc::new(crate::value::EnumVal { enum_id: *eid, variant: *vi, fields: vs }))),
        CExpr::ToFloat(inner) => match const_value(inner)? {
            Value::Int(i) => Some(Value::Float(i as f64)),
            other => Some(other),
        },
        CExpr::MkOk(inner) => const_value(inner).map(Value::ok),
        _ => None,
    }
}

pub fn fold_const(ce: CExpr) -> CExpr {
    match const_value(&ce) {
        Some(v) => CExpr::Const(v),
        None => ce,
    }
}

pub fn module_name_of(path: &str) -> String {
    let p = path.replace('\\', "/");
    let base = p.rsplit('/').next().unwrap_or(&p);
    base.strip_suffix(".iris").unwrap_or(base).to_string()
}
