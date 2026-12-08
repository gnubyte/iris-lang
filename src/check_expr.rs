//! Expression and call checking (second half of the checker).

use crate::ast::{self, BinOp, CmpOp, ExprKind};
use crate::check::*;
use crate::ir::*;
use crate::diag::{closest, Diag, Edit, Span};
use crate::fmt::parse_fmt_spec;
use crate::types::*;
use crate::value::Value;
use std::collections::HashSet;

type Narrows = Vec<(String, Type)>;

fn boxed(e: CExpr) -> Box<CExpr> {
    Box::new(e)
}

fn none() -> CExpr {
    CExpr::Const(Value::None)
}

/// Global functions the checker types specially.
const SPECIALS: &[&str] = &[
    "print", "eprint", "len", "str", "repr", "int", "float", "bool", "abs", "min", "max", "sum", "range", "sorted", "reversed", "enumerate", "zip", "any", "all",
    "round", "list", "set", "dict", "tuple", "ord", "chr", "divmod", "input", "exit", "quit", "map", "filter", "Ok", "Err", "Some", "isinstance", "type", "open",
    "hasattr", "getattr", "setattr", "id", "hash", "iter", "next", "super", "frozenset", "pow",
];

impl<'a> Checker<'a> {
    pub fn expr(&mut self, e: &ast::Expr, expect: Option<&Type>) -> (CExpr, Type) {
        match &e.kind {
            ExprKind::Int(v) => {
                if let Some(t) = expect {
                    if matches!(self.strip_wrappers(t), Type::Float) {
                        return (CExpr::Const(Value::Float(*v as f64)), Type::Float);
                    }
                }
                (CExpr::Const(Value::Int(*v)), Type::Int)
            }
            ExprKind::Float(v) => (CExpr::Const(Value::Float(*v)), Type::Float),
            ExprKind::Str(s) => (CExpr::Const(Value::str(s)), Type::Str),
            ExprKind::Bool(b) => (CExpr::Const(Value::Bool(*b)), Type::Bool),
            ExprKind::None => (none(), Type::NoneT),
            ExprKind::Ellipsis => {
                self.diags.push(Diag::error("E0114", e.span, "`...` is only allowed as a placeholder statement").help("write a real expression here"));
                (none(), Type::Unknown)
            }
            ExprKind::Error => (none(), Type::Unknown),
            ExprKind::FStr(parts) => self.fstring(parts),
            ExprKind::Name(n) => self.name(e, n, expect),
            ExprKind::Attr(obj, field) => self.attr(e, obj, field, expect),
            ExprKind::Index(obj, idx) => self.index(e, obj, idx),
            ExprKind::Slice(obj, a, b, c) => self.slice(e, obj, a.as_deref(), b.as_deref(), c.as_deref()),
            ExprKind::Call { func, args } => self.call(e, func, args, expect),
            ExprKind::Unary(op, x) => {
                let (ce, ty) = self.expr(x, expect);
                let ty = self.prune(&ty);
                match (op, &ty) {
                    (ast::UnOp::Neg, Type::Int) => match ce {
                        CExpr::Const(Value::Int(i)) => (CExpr::Const(Value::Int(i.wrapping_neg())), Type::Int),
                        other => (CExpr::Neg(boxed(other), e.span), Type::Int),
                    },
                    (ast::UnOp::Neg, Type::Float) => match ce {
                        CExpr::Const(Value::Float(f)) => (CExpr::Const(Value::Float(-f)), Type::Float),
                        other => (CExpr::Neg(boxed(other), e.span), Type::Float),
                    },
                    (ast::UnOp::Pos, Type::Int) | (ast::UnOp::Pos, Type::Float) => (ce, ty),
                    (ast::UnOp::Invert, Type::Int) => (CExpr::Invert(boxed(ce)), Type::Int),
                    (_, Type::Unknown) => (ce, Type::Unknown),
                    _ => {
                        let shown = self.show(&ty);
                        let sym = match op {
                            ast::UnOp::Neg => "-",
                            ast::UnOp::Pos => "+",
                            ast::UnOp::Invert => "~",
                        };
                        self.err("E0316", e.span, format!("unary `{}` is not defined for `{}`", sym, shown));
                        (ce, Type::Unknown)
                    }
                }
            }
            ExprKind::Binary(op, a, b) => {
                let (l, lt) = self.expr(a, None);
                let hint = if self.prune(&lt) == Type::Float { Some(Type::Float) } else { None };
                let (r, rt) = self.expr(b, hint.as_ref());
                self.binary_typed(*op, l, lt, r, rt, e.span, a.span, b.span)
            }
            ExprKind::Compare(left, rest) => self.compare(e, left, rest),
            ExprKind::And(a, b) => self.bool_op(e, a, b, true),
            ExprKind::Or(a, b) => self.bool_op(e, a, b, false),
            ExprKind::Not(_) => {
                let (c, _, _) = self.cond(e);
                (c, Type::Bool)
            }
            ExprKind::IfExp { cond, then, els } => {
                let (c, t_narrow, f_narrow) = self.cond(cond);
                let saved = self.f.narrowed.clone();
                self.apply_narrows(&t_narrow);
                let (tc, tt) = self.expr(then, expect);
                self.f.narrowed = saved.clone();
                self.f.narrowed.resize(self.f.assigned.len(), None);
                self.apply_narrows(&f_narrow);
                let (ec, et) = self.expr(els, expect);
                self.f.narrowed = saved;
                self.f.narrowed.resize(self.f.assigned.len(), None);
                match self.join(&tt, &et) {
                    Some(j) => {
                        let tc = self.coerce(tc, &tt, &j, then.span, "conditional branch");
                        let ec = self.coerce(ec, &et, &j, els.span, "conditional branch");
                        (CExpr::IfExp(boxed(c), boxed(tc), boxed(ec)), j)
                    }
                    None => {
                        // Two different classes where an interface is expected: each branch converts on its own.
                        if let Some(want) = expect {
                            let want = want.clone();
                            if self.resolve(&want).has_iface() {
                                if let (Ok(t2), Ok(e2)) = (self.try_coerce(tc.clone(), &tt, &want), self.try_coerce(ec.clone(), &et, &want)) {
                                    return (CExpr::IfExp(boxed(c), boxed(t2), boxed(e2)), want);
                                }
                            }
                        }
                        let (a, b) = (self.show(&tt), self.show(&et));
                        let mut d = Diag::error("E0319", e.span, format!("the two branches have different types: `{}` and `{}`", a, b));
                        if let Some(iface) = self.common_iface(&[tt.clone(), et.clone()]) {
                            d = d.help(format!("both provide `{}`: say so where the value is used, e.g. `x: {} = ... if ... else ...`", iface, iface));
                        }
                        self.diags.push(d);
                        (CExpr::IfExp(boxed(c), boxed(tc), boxed(ec)), Type::Unknown)
                    }
                }
            }
            ExprKind::List(items) => {
                let want = expect.and_then(|t| match self.strip_wrappers(t) {
                    Type::List(x) => Some((*x).clone()),
                    _ => None,
                });
                let (ces, ty) = self.elements(items, want, "list");
                (CExpr::List(ces), Type::list(ty))
            }
            ExprKind::Set(items) => {
                let want = expect.and_then(|t| match self.strip_wrappers(t) {
                    Type::Set(x) => Some((*x).clone()),
                    _ => None,
                });
                let (ces, ty) = self.elements(items, want, "set");
                (CExpr::Set(ces), Type::set(ty))
            }
            ExprKind::Tuple(items) => {
                let wants: Option<Vec<Type>> = expect.and_then(|t| match self.strip_wrappers(t) {
                    Type::Tuple(ts) if ts.len() == items.len() => Some(ts.to_vec()),
                    _ => None,
                });
                let mut ces = Vec::new();
                let mut tys = Vec::new();
                for (i, it) in items.iter().enumerate() {
                    let w = wants.as_ref().map(|ws| ws[i].clone());
                    let (ce, ty) = self.expr(it, w.as_ref());
                    match w {
                        Some(w) => {
                            ces.push(self.coerce(ce, &ty, &w, it.span, "tuple element"));
                            tys.push(w);
                        }
                        None => {
                            ces.push(ce);
                            tys.push(ty);
                        }
                    }
                }
                (CExpr::Tuple(ces), Type::tuple(tys))
            }
            ExprKind::Dict(pairs) => {
                let want = expect.and_then(|t| match self.strip_wrappers(t) {
                    Type::Dict(k, v) => Some(((*k).clone(), (*v).clone())),
                    _ => None,
                });
                let keys: Vec<ast::Expr> = pairs.iter().map(|(k, _)| k.clone()).collect();
                let vals: Vec<ast::Expr> = pairs.iter().map(|(_, v)| v.clone()).collect();
                let (kces, kty) = self.elements(&keys, want.as_ref().map(|w| w.0.clone()), "dict key");
                let (vces, vty) = self.elements(&vals, want.as_ref().map(|w| w.1.clone()), "dict value");
                (CExpr::Dict(kces.into_iter().zip(vces).collect()), Type::dict(kty, vty))
            }
            ExprKind::ListComp { elt, clauses } => self.comprehension(CompKind::List, elt, None, clauses, expect),
            ExprKind::SetComp { elt, clauses } => self.comprehension(CompKind::Set, elt, None, clauses, expect),
            ExprKind::DictComp { key, value, clauses } => self.comprehension(CompKind::Dict, key, Some(value), clauses, expect),
            ExprKind::Lambda { params, body } => self.lambda(e, params, body, expect),
            ExprKind::Try(x) => self.try_expr(e, x),
            ExprKind::Await(x) => {
                let (ce, ty) = self.expr(x, None);
                match self.prune(&ty) {
                    Type::Task(inner) => (CExpr::Await(boxed(ce), e.span), (*inner).clone()),
                    Type::List(inner) if matches!(self.prune(&inner), Type::Task(_)) => {
                        let t = match self.prune(&inner) {
                            Type::Task(t) => (*t).clone(),
                            _ => Type::Unknown,
                        };
                        (CExpr::Await(boxed(ce), e.span), Type::list(t))
                    }
                    Type::Unknown => (ce, Type::Unknown),
                    other => {
                        let shown = self.show(&other);
                        self.diags.push(
                            Diag::error("E0116", e.span, format!("`await` needs a `Task` (from `spawn`), found `{}`", shown))
                                .help("Iris functions are called directly and wait for I/O by themselves; use `spawn f(x)` + `await task` only to run things concurrently")
                                .fix("remove `await`", Span::new(e.span.file, e.span.lo, x.span.lo), "", true),
                        );
                        (ce, other)
                    }
                }
            }
            ExprKind::Spawn(x) => {
                if !matches!(x.kind, ExprKind::Call { .. }) {
                    self.diags.push(Diag::error("E0115", e.span, "`spawn` needs a function call").help("write `task = spawn f(x)`, then `result = await task`"));
                    return (none(), Type::Unknown);
                }
                let (ce, ty) = self.expr(x, None);
                if let CExpr::Call(_, _, wb, _) | CExpr::CallMethod(_, _, _, wb, _) = &ce {
                    if !wb.is_empty() {
                        self.diags.push(Diag::error("E0410", x.span, "a spawned call cannot take `mut` arguments: tasks never share mutable state").help("return the new value from the task instead"));
                    }
                }
                (CExpr::Spawn(boxed(ce), e.span), Type::task(ty))
            }
        }
    }

    /// Look through `T?` / `Result[T]` when using an expected type as a hint.
    fn strip_wrappers(&self, t: &Type) -> Type {
        let mut cur = self.prune(t);
        loop {
            match &cur {
                Type::Option(x) | Type::Result(x) => cur = self.prune(x),
                _ => return cur,
            }
        }
    }

    /// Check a homogeneous sequence of elements and compute the element type.
    fn elements(&mut self, items: &[ast::Expr], want: Option<Type>, what: &str) -> (Vec<CExpr>, Type) {
        if let Some(w) = want {
            let mut ces = Vec::new();
            for it in items {
                let (ce, ty) = self.expr(it, Some(&w));
                ces.push(self.coerce(ce, &ty, &w, it.span, &format!("{} element", what)));
            }
            return (ces, w);
        }
        if items.is_empty() {
            return (Vec::new(), self.fresh());
        }
        let mut parts: Vec<(CExpr, Type, Span)> = Vec::new();
        for it in items {
            let (ce, ty) = self.expr(it, None);
            parts.push((ce, ty, it.span));
        }
        let mut joined = parts[0].1.clone();
        for (_, ty, span) in parts.iter().skip(1) {
            match self.join(&joined, ty) {
                Some(j) => joined = j,
                None => {
                    // Mixed values that are all JSON-compatible form JSON data: `{"model": m, "max_tokens": 100}`.
                    if what != "set" && what != "dict key" && parts.iter().all(|(_, t, _)| self.json_compatible(t)) {
                        joined = Type::Json;
                        break;
                    }
                    let (a, b) = (self.show(&joined), self.show(ty));
                    // Different classes that share an interface: the annotation is what is missing.
                    let tys: Vec<Type> = parts.iter().map(|(_, t, _)| t.clone()).collect();
                    let help = match self.common_iface(&tys) {
                        Some(iface) => format!("these classes all provide `{}`: annotate the collection so its elements are `{}`s, e.g. `xs: list[{}] = [...]`", iface, iface, iface),
                        None => "use a tuple or a class for mixed data, or an `enum` for alternatives".to_string(),
                    };
                    self.diags.push(Diag::error("E0319", *span, format!("{} elements must all have the same type, found `{}` and `{}`", what, a, b)).help(help));
                    joined = Type::Unknown;
                    break;
                }
            }
        }
        let mut ces = Vec::new();
        for (ce, ty, span) in parts {
            ces.push(self.coerce(ce, &ty, &joined, span, &format!("{} element", what)));
        }
        (ces, joined)
    }

    /// An interface that every one of these class/enum types provides, if there is one.
    fn common_iface(&mut self, tys: &[Type]) -> Option<String> {
        let tys: Vec<Type> = tys.iter().map(|t| self.resolve(t)).collect();
        if tys.is_empty() || !tys.iter().all(|t| matches!(t, Type::Class(..) | Type::Enum(..))) {
            return None;
        }
        for iid in 0..self.meta.ifaces.len() as u32 {
            if self.meta.ifaces[iid as usize].methods.is_empty() {
                continue;
            }
            if tys.iter().all(|t| self.conforms(t, iid).is_ok()) {
                return Some(self.meta.ifaces[iid as usize].name.clone());
            }
        }
        None
    }

    // -------------------------------------------------------------- names

    fn name(&mut self, e: &ast::Expr, name: &str, expect: Option<&Type>) -> (CExpr, Type) {
        if let Some(var) = self.f.resolve(name) {
            if !self.f.assigned[var.idx] {
                self.diags.push(
                    Diag::error("E0202", e.span, format!("`{}` may not have a value here", name)).help(format!("assign `{}` on every path before this point (for example give it a default before the `if`/loop)", name)),
                );
            }
            let ty = self.f.narrowed[var.idx].clone().unwrap_or(var.ty.clone());
            let ce = match var.root {
                Root::Local(s) => CExpr::Local(s),
                Root::Global(g) => CExpr::Global(g),
            };
            return (ce, ty);
        }
        match self.lookup_item(name) {
            Some(Item::Global(g)) => {
                if self.f.kind != CtxKind::Init {
                    self.f.globals_read.insert(name.to_string());
                }
                match self.globals[g as usize].ty.clone() {
                    Some(ty) => (CExpr::Global(g), ty),
                    None => {
                        self.err("E0202", e.span, format!("`{}` is used before it is assigned", name));
                        (none(), Type::Unknown)
                    }
                }
            }
            Some(Item::Fn(fid)) => self.fn_value(fid, e.span),
            Some(Item::Variant(eid, vi)) => {
                if self.meta.enums[eid as usize].variants[vi as usize].fields.is_empty() {
                    let ty = self.enum_type(eid, expect);
                    (CExpr::Variant(eid, vi, Vec::new()), ty)
                } else {
                    if let Some(f) = self.variant_as_fn(e, eid, vi, expect) {
                        return f;
                    }
                    self.err("E0207", e.span, format!("variant `{}` carries data: call it like `{}(...)`", name, name));
                    (none(), Type::Unknown)
                }
            }
            Some(Item::Class(_)) | Some(Item::Enum(_)) | Some(Item::Iface(_)) | Some(Item::Module(_)) | Some(Item::Namespace(_)) | Some(Item::Goal(_)) => {
                self.diags.push(Diag::error("E0207", e.span, format!("`{}` is not a value", name)).help("call it or access a member"));
                (none(), Type::Unknown)
            }
            None => {
                if name == "__name__" {
                    let is_entry = self.f.module == self.entry_module;
                    let v = if is_entry { "__main__".to_string() } else { self.modules[self.f.module].name.clone() };
                    return (CExpr::Const(Value::str(v)), Type::Str);
                }
                if SPECIALS.contains(&name) {
                    // Built-in used as a value (`map(str, xs)`, `key=len`): wrap it in a lambda.
                    let x = ast::Ident { name: "__x".to_string(), span: e.span };
                    let call = ast::Expr {
                        kind: ExprKind::Call {
                            func: Box::new(ast::Expr { kind: ExprKind::Name(name.to_string()), span: e.span }),
                            args: vec![ast::Arg { name: None, value: ast::Expr { kind: ExprKind::Name("__x".to_string()), span: e.span } }],
                        },
                        span: e.span,
                    };
                    return self.lambda(e, &[x], &call, expect);
                }
                self.undefined_name(e.span, name);
                (none(), Type::Unknown)
            }
        }
    }

    /// Resolve an expression that names a module-level item rather than a value:
    /// `math`, `shapes`, `Shape`, `shapes.Shape`.
    fn static_item(&mut self, e: &ast::Expr) -> Option<Item> {
        match &e.kind {
            ExprKind::Name(n) => {
                if self.f.resolve(n).is_some() {
                    None
                } else {
                    self.lookup_item(n)
                }
            }
            ExprKind::Attr(inner, name) => match self.static_item(inner)? {
                Item::Module(mi) => match self.modules[mi].items.get(&name.name).cloned() {
                    Some(item @ (Item::Module(_) | Item::Enum(_) | Item::Class(_) | Item::Iface(_))) => Some(item),
                    _ => None,
                },
                _ => None,
            },
            // `Stack[int]`, `Maybe[str]`: a generic class or enum with explicit type arguments.
            ExprKind::Index(inner, _) => match self.static_item(inner)? {
                item @ (Item::Enum(_) | Item::Class(_)) => Some(item),
                _ => None,
            },
            _ => None,
        }
    }

    /// A data-carrying variant where a function is wanted (`ui.input(text, Msg.Draft)`,
    /// `map(Shape.Circle, radii)`): the constructor as a function of its fields.
    fn variant_as_fn(&mut self, e: &ast::Expr, eid: u32, vi: u32, expect: Option<&Type>) -> Option<(CExpr, Type)> {
        match expect.map(|t| self.strip_wrappers(t)) {
            Some(Type::Fn(..)) | Some(Type::Var(_)) => {}
            _ => return None,
        }
        let n = self.meta.enums[eid as usize].variants[vi as usize].fields.len();
        let params: Vec<ast::Ident> = (0..n).map(|i| ast::Ident { name: format!("__field{}", i), span: e.span }).collect();
        let args = params.iter().map(|p| ast::Arg { name: None, value: ast::Expr { kind: ExprKind::Name(p.name.clone()), span: e.span } }).collect();
        let call = ast::Expr { kind: ExprKind::Call { func: Box::new(e.clone()), args }, span: e.span };
        Some(self.lambda(e, &params, &call, expect))
    }

    /// Does this expression name a variant constructor (`Draft`, `Msg.Draft`, `messages.Draft`)?
    fn variant_ref(&mut self, e: &ast::Expr) -> bool {
        match &e.kind {
            ExprKind::Name(n) => matches!(self.lookup_item(n), Some(Item::Variant(..))),
            ExprKind::Attr(obj, v) => match self.static_item(obj) {
                Some(Item::Enum(eid)) => self.meta.enums[eid as usize].variant_index(&v.name).is_some(),
                Some(Item::Module(mi)) => matches!(self.modules[mi].items.get(&v.name), Some(Item::Variant(..))),
                _ => false,
            },
            _ => false,
        }
    }

    /// Is this value handler a pure placement — a variant constructor, or a lambda that hands
    /// its parameter straight to one? Only then can the message travel through the page as data.
    fn places_value(&mut self, e: &ast::Expr) -> bool {
        match &e.kind {
            ExprKind::Name(_) | ExprKind::Attr(..) => self.variant_ref(e),
            ExprKind::Lambda { params, body } if params.len() == 1 => {
                let p = &params[0].name;
                let ExprKind::Call { func, args } = &body.kind else { return false };
                if !self.variant_ref(func) {
                    return false;
                }
                let mut direct = 0;
                for a in args {
                    if matches!(&a.value.kind, ExprKind::Name(n) if n == p) {
                        direct += 1;
                        continue;
                    }
                    let mut used = false;
                    walk_expr(&a.value, &mut |x| {
                        if matches!(&x.kind, ExprKind::Name(n) if n == p) {
                            used = true;
                        }
                    });
                    if used {
                        return false;
                    }
                }
                direct >= 1
            }
            _ => false,
        }
    }

    /// The first part of a type that cannot travel as JSON data (a function, a task, a value of
    /// an interface type), if there is one.
    fn not_data(&self, t: &Type, seen: &mut Vec<(bool, u32)>) -> Option<Type> {
        match t {
            Type::Fn(..) | Type::Task(_) | Type::Iface(_) => Some(t.clone()),
            Type::List(x) | Type::Set(x) | Type::Option(x) | Type::Result(x) => self.not_data(x, seen),
            Type::Dict(k, v) => self.not_data(k, seen).or_else(|| self.not_data(v, seen)),
            Type::Tuple(xs) => xs.iter().find_map(|x| self.not_data(x, seen)),
            Type::Class(id, args) => {
                if seen.contains(&(false, *id)) {
                    return None;
                }
                seen.push((false, *id));
                let fields: Vec<Type> = self.meta.classes[*id as usize].fields.iter().map(|f| f.ty.subst(args)).collect();
                fields.iter().find_map(|f| self.not_data(f, seen))
            }
            Type::Enum(id, args) => {
                if seen.contains(&(true, *id)) {
                    return None;
                }
                seen.push((true, *id));
                let fields: Vec<Type> = self.meta.enums[*id as usize].variants.iter().flat_map(|v| v.fields.iter().map(|(_, f)| f.subst(args))).collect();
                fields.iter().find_map(|f| self.not_data(f, seen))
            }
            _ => None,
        }
    }

    /// The messages a view attaches to its elements must be the ones the app's `update` takes,
    /// and a value handler must be something the page can carry as data.
    pub fn check_ui_messages(&mut self) {
        // The app's message type: the second parameter of `update` in the entry module.
        let entry = self.entry_module;
        let items = &self.modules[entry].items;
        let update = match (items.get("init"), items.get("update"), items.get("view")) {
            (Some(Item::Fn(_)), Some(Item::Fn(u)), Some(Item::Fn(_))) if self.sigs[*u as usize].params.len() == 2 => Some(*u as usize),
            _ => None,
        };
        let app_msg: Option<Type> = update.map(|u| self.resolve(&self.sigs[u].params[1].ty));
        // A message crosses the page as JSON and is decoded again, so it has to be plain data.
        if let (Some(u), Some(Type::Enum(eid, _))) = (update, &app_msg) {
            let info = self.meta.enums[*eid as usize].clone();
            for v in &info.variants {
                let mut seen = vec![(true, *eid)];
                if let Some(bad) = v.fields.iter().find_map(|(_, f)| self.not_data(f, &mut seen)) {
                    let shown = self.show(&bad);
                    self.diags.push(
                        Diag::error("E0362", self.sigs[u].params[1].span, format!("a message must be plain data, but `{}.{}` carries a `{}`", info.name, v.name, shown))
                            .help("messages travel through the page as JSON: keep functions, tasks and values of interface types in the model or in `update`, and send an id or a name instead"),
                    );
                    break;
                }
            }
        }
        let sinks = std::mem::take(&mut self.ui_sinks);
        if sinks.is_empty() {
            return;
        }
        let event_ty = Type::class(self.class_ids.get("Event").copied().unwrap_or(0));
        for sink in sinks {
            let ty = self.resolve(&sink.ty);
            if ty.has_vars() || ty.has_params() || matches!(ty, Type::Unknown | Type::NoneT) {
                continue;
            }
            let span = sink.arg.span;
            // A value handler is a function from the element's text to the message.
            let sent = match &ty {
                Type::Fn(ps, ret) => {
                    let takes_text = ps.len() == 1 && matches!(self.prune(&ps[0]), Type::Str);
                    let places = takes_text && self.with_module(sink.module, |ck| ck.places_value(&sink.arg));
                    if !places {
                        let shown = self.show(&ty);
                        self.diags.push(
                            Diag::error("E0361", span, format!("a value handler must put the element's text straight into a message, but this is a `{}`", shown)).help(
                                "pass the variant that receives the text (`Msg.Draft`), or `lambda text: Msg.Rename(id, text)`; the text arrives unchanged, so convert or validate it in `update`. To send a fixed message, pass it directly (`Msg.Add`)",
                            ),
                        );
                        continue;
                    }
                    (**ret).clone()
                }
                other => other.clone(),
            };
            let Some(app) = &app_msg else { continue };
            let fits = if *app == event_ty { sent == Type::Str } else { sent == *app };
            if fits {
                continue;
            }
            let (sent_s, app_s) = (self.show(&sent), self.show(app));
            if *app == event_ty {
                self.diags.push(
                    Diag::error("E0360", span, format!("this element sends a `{}` message, but `update` takes an `Event`", sent_s))
                        .help(format!("to receive typed messages declare `def update(mut model: Model, msg: {}):` and `match msg:`; a string event is sent by name, e.g. `ui.button(\"Add\", \"add\")`", sent_s)),
                );
            } else if let Type::Enum(eid, _) = app {
                let info = self.meta.enums[*eid as usize].clone();
                let shapes: Vec<String> = info.variants.iter().map(|v| if v.fields.is_empty() { format!("{}.{}", info.name, v.name) } else { format!("{}.{}({})", info.name, v.name, v.fields.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")) }).collect();
                let mut d = match (&sent, &sink.arg.kind) {
                    (Type::Str, ExprKind::Str(name)) => Diag::error("E0360", span, format!("this element sends the string event \"{}\", but `update` takes a `{}`", name, app_s)),
                    _ => Diag::error("E0360", span, format!("this element sends a `{}`, but `update` takes a `{}`", sent_s, app_s)),
                };
                d = d.help(format!("pass one of the app's messages: {}", shapes.join(", ")));
                // "add" -> Msg.Add when a variant of that name exists and can stand here as it is:
                // one without data, or one whose single `str` field receives the element's text.
                if let ExprKind::Str(name) = &sink.arg.kind {
                    let key = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
                    let usable = |v: &&VariantInfo| v.fields.is_empty() || (v.fields.len() == 1 && v.fields[0].1 == Type::Str);
                    if let Some(v) = info.variants.iter().filter(usable).find(|v| key(&v.name) == key(name)) {
                        let text = format!("{}.{}", info.name, v.name);
                        d = d.fix(format!("send `{}`", text), span, text, false);
                    }
                }
                self.diags.push(d);
            }
        }
    }

    /// The type written by `Stack[int]` / `Maybe[str]` in expression position, if `e` has that form.
    fn explicit_generic(&mut self, e: &ast::Expr) -> Option<Type> {
        match &e.kind {
            ExprKind::Index(..) => Some(self.type_from_expr(e)),
            _ => None,
        }
    }

    /// Type arguments for a value of generic class/enum `id` built here: those of the expected
    /// type when it is the same class, fresh inference variables otherwise.
    fn ctor_type_args(&mut self, is_enum: bool, id: u32, expect: Option<&Type>) -> Vec<Type> {
        let n = if is_enum { self.meta.enums[id as usize].tparams.len() } else { self.meta.classes[id as usize].tparams.len() };
        if n == 0 {
            return Vec::new();
        }
        if let Some(t) = expect {
            match self.strip_wrappers(t) {
                Type::Class(i, a) if !is_enum && i == id && a.len() == n => return a.to_vec(),
                Type::Enum(i, a) if is_enum && i == id && a.len() == n => return a.to_vec(),
                _ => {}
            }
        }
        (0..n).map(|_| self.fresh()).collect()
    }

    fn enum_type(&mut self, eid: u32, expect: Option<&Type>) -> Type {
        Type::Enum(eid, std::sync::Arc::new(self.ctor_type_args(true, eid, expect)))
    }

    fn fn_value(&mut self, fid: FnId, span: Span) -> (CExpr, Type) {
        let sig = self.sigs[fid as usize].clone();
        if sig.ntparams > 0 || sig.params.iter().any(|p| p.is_mut) || sig.builtin.is_some() {
            self.diags.push(Diag::error("E0207", span, format!("`{}` cannot be used as a value directly", sig.name)).help("wrap it in a lambda: `lambda x: f(x)`"));
            return (none(), Type::Unknown);
        }
        self.add_callee(fid);
        let ty = Type::func(sig.params.iter().map(|p| p.ty.clone()).collect(), sig.ret.clone());
        (CExpr::Closure(fid, Vec::new()), ty)
    }

    fn undefined_name(&mut self, span: Span, name: &str) {
        let simple: Option<(&str, &str)> = match name {
            "true" => Some(("True", "booleans are `True` and `False`")),
            "false" => Some(("False", "booleans are `True` and `False`")),
            "null" | "nil" | "none" | "undefined" | "NULL" | "nullptr" => Some(("None", "the absent value is `None`")),
            "this" => Some(("self", "the receiver is called `self`")),
            "println" | "console" | "printf" | "puts" | "echo" => Some(("print", "output is `print(...)`")),
            _ => None,
        };
        if let Some((fix, why)) = simple {
            self.diags.push(Diag::error("E0201", span, format!("undefined name `{}`", name)).help(why).fix(format!("use `{}`", fix), span, fix, true));
            return;
        }
        let mut candidates: Vec<String> = self.f.vars.keys().cloned().collect();
        candidates.extend(self.modules[self.f.module].items.keys().cloned());
        candidates.extend(self.modules[0].items.keys().cloned());
        candidates.extend(SPECIALS.iter().map(|s| s.to_string()));
        candidates.extend(NAMESPACES.iter().map(|s| s.to_string()));
        let mut d = Diag::error("E0201", span, format!("undefined name `{}`", name));
        let hint = match name {
            "sys" => Some("use `env.args()` for arguments and `exit(code)` to stop"),
            "os" => Some("file access is in `fs` (`fs.read`, `fs.exists`, ...); environment variables in `env.get(name)`"),
            "re" => Some("Iris has no regex module yet; use `str` methods"),
            "requests" => Some("use `http.get(url)?` / `http.post(url, body)?`"),
            "self" => Some("`self` exists only inside methods declared as `def name(self, ...)` in a class"),
            _ => None,
        };
        if let Some(h) = hint {
            d = d.help(h);
        } else if let Some(s) = closest(name, candidates.iter().map(|s| s.as_str())) {
            d = d.fix(format!("did you mean `{}`?", s), span, s, false);
        } else {
            d = d.help("variables are created by assignment (`name = value`) before use; there are no imports for built-ins");
        }
        self.diags.push(d);
    }

    // ------------------------------------------------------ attributes

    fn attr(&mut self, e: &ast::Expr, obj: &ast::Expr, field: &ast::Ident, expect: Option<&Type>) -> (CExpr, Type) {
        // Static receivers: namespaces, modules, enums (possibly nested: `module.Enum.Variant`).
        let static_name = self.sources.snippet(obj.span).to_string();
        let static_item = self.static_item(obj);
        let unbound_name = matches!(&obj.kind, ExprKind::Name(n) if self.f.resolve(n).is_none());
        if static_item.is_some() || unbound_name {
            let n = &static_name;
            {
                match static_item {
                    Some(Item::Namespace(ns)) => {
                        if ns == "math" {
                            let c = match field.name.as_str() {
                                "pi" => Some(std::f64::consts::PI),
                                "e" => Some(std::f64::consts::E),
                                "tau" => Some(std::f64::consts::TAU),
                                "inf" => Some(f64::INFINITY),
                                "nan" => Some(f64::NAN),
                                _ => None,
                            };
                            if let Some(c) = c {
                                return (CExpr::Const(Value::Float(c)), Type::Float);
                            }
                        }
                        self.diags.push(Diag::error("E0205", field.span, format!("`{}.{}` is a function; call it", ns, field.name)));
                        return (none(), Type::Unknown);
                    }
                    Some(Item::Module(mi)) => {
                        return match self.modules[mi].items.get(&field.name).cloned() {
                            Some(Item::Global(g)) => match self.globals[g as usize].ty.clone() {
                                Some(ty) => (CExpr::Global(g), ty),
                                None => {
                                    self.err("E0202", e.span, format!("`{}.{}` is used before it is assigned", n, field.name));
                                    (none(), Type::Unknown)
                                }
                            },
                            Some(Item::Fn(fid)) => self.fn_value(fid, e.span),
                            Some(Item::Variant(eid, vi)) => {
                                if !self.meta.enums[eid as usize].variants[vi as usize].fields.is_empty() {
                                    if let Some(f) = self.variant_as_fn(e, eid, vi, expect) {
                                        return f;
                                    }
                                    self.err("E0207", e.span, format!("variant `{}.{}` carries data: call it like `{}.{}(...)`", n, field.name, n, field.name));
                                    return (none(), Type::Unknown);
                                }
                                let ty = self.enum_type(eid, expect);
                                (CExpr::Variant(eid, vi, Vec::new()), ty)
                            }
                            _ => {
                                self.err("E0205", field.span, format!("module `{}` has no value `{}`", n, field.name));
                                (none(), Type::Unknown)
                            }
                        };
                    }
                    Some(Item::Enum(eid)) => {
                        let explicit = self.explicit_generic(obj);
                        let info = &self.meta.enums[eid as usize];
                        return match info.variant_index(&field.name) {
                            Some(vi) if info.variants[vi].fields.is_empty() => {
                                let ty = self.enum_type(eid, explicit.as_ref().or(expect));
                                (CExpr::Variant(eid, vi as u32, Vec::new()), ty)
                            }
                            Some(vi) => {
                                if let Some(f) = self.variant_as_fn(e, eid, vi as u32, expect) {
                                    return f;
                                }
                                self.err("E0207", e.span, format!("variant `{}.{}` carries data: call it like `{}.{}(...)`", n, field.name, n, field.name));
                                (none(), Type::Unknown)
                            }
                            None => {
                                let names: Vec<String> = info.variants.iter().map(|v| v.name.clone()).collect();
                                let mut d = Diag::error("E0205", field.span, format!("enum `{}` has no variant `{}`", n, field.name)).help(format!("variants: {}", names.join(", ")));
                                if let Some(s) = closest(&field.name, names.iter().map(|s| s.as_str())) {
                                    d = d.fix(format!("did you mean `{}`?", s), field.span, s, false);
                                }
                                self.diags.push(d);
                                (none(), Type::Unknown)
                            }
                        };
                    }
                    _ => {}
                }
                if n == "sys" && field.name == "argv" {
                    self.diags.push(Diag::error("E0201", e.span, "`sys.argv` does not exist in Iris").help("use `env.args()`, which returns the arguments after the program name").fix("use `env.args()`", e.span, "env.args()", false));
                    return (none(), Type::Unknown);
                }
            }
        }
        let (ce, ty) = self.expr(obj, None);
        let ty = self.prune(&ty);
        match &ty {
            Type::Class(cid, targs) => {
                let info = &self.meta.classes[*cid as usize];
                if let Some(i) = info.field_index(&field.name) {
                    return (CExpr::Field(boxed(ce), i as u32), info.fields[i].ty.subst(targs));
                }
                if info.methods.contains_key(&field.name) {
                    self.diags.push(Diag::error("E0205", field.span, format!("`{}` is a method; call it: `.{}(...)`", field.name, field.name)));
                    return (none(), Type::Unknown);
                }
                let mut names: Vec<String> = info.fields.iter().map(|f| f.name.clone()).collect();
                names.extend(info.methods.keys().cloned());
                let cname = info.name.clone();
                let mut d = Diag::error("E0206", field.span, format!("`{}` has no field `{}`", cname, field.name));
                if let Some(s) = closest(&field.name, names.iter().map(|s| s.as_str())) {
                    d = d.fix(format!("did you mean `{}`?", s), field.span, s, false);
                } else {
                    d = d.help(format!("fields of `{}`: {}", cname, names.join(", ")));
                }
                self.diags.push(d);
                (none(), Type::Unknown)
            }
            Type::Tuple(ts) => match field.name.parse::<usize>() {
                Ok(i) if i < ts.len() => (CExpr::Index(boxed(ce), boxed(CExpr::Const(Value::Int(i as i64))), e.span), ts[i].clone()),
                _ => {
                    self.diags.push(Diag::error("E0206", field.span, "tuples have no named fields").help("index it (`t[0]`) or unpack it (`a, b = t`)"));
                    (none(), Type::Unknown)
                }
            },
            Type::Option(inner) => {
                let shown = self.show(&inner);
                self.diags.push(
                    Diag::error("E0314", obj.span, format!("this value may be `None`; cannot read `.{}` of a `{}?`", field.name, shown))
                        .help("store it in a variable and test it first: `x = ...` then `if x is not None:`; or use `.unwrap_or(default)`"),
                );
                (none(), Type::Unknown)
            }
            Type::Result(_) => {
                self.diags.push(Diag::error("E0314", obj.span, format!("this is a `Result`; unwrap it before reading `.{}`", field.name)).help("add `?`, or `match` on `Ok(v)` / `Err(e)`"));
                (none(), Type::Unknown)
            }
            Type::Unknown => (none(), Type::Unknown),
            Type::Iface(iid) => {
                let info = &self.meta.ifaces[*iid as usize];
                let names: Vec<String> = info.methods.iter().map(|m| m.name.clone()).collect();
                let d = if names.contains(&field.name) {
                    Diag::error("E0205", field.span, format!("`{}` is a method; call it: `.{}(...)`", field.name, field.name))
                } else {
                    Diag::error("E0206", field.span, format!("cannot read `.{}` through interface `{}`: an interface promises methods, not fields", field.name, info.name)).help(format!(
                        "`{}` declares: {}. To make a value available to every user of the interface, add a method for it, e.g. `def {}(self) -> T`",
                        info.name,
                        if names.is_empty() { "no methods".to_string() } else { names.join(", ") },
                        field.name
                    ))
                };
                self.diags.push(d);
                (none(), Type::Unknown)
            }
            Type::Enum(eid, _) => {
                let name = self.meta.enums[*eid as usize].name.clone();
                self.diags.push(Diag::error("E0206", field.span, format!("cannot read `.{}` of enum `{}` directly", field.name, name)).help("use `match value:` with `case Variant(field):` to get at a variant's data"));
                (none(), Type::Unknown)
            }
            other => {
                let shown = self.show(&other);
                let mut d = Diag::error("E0206", field.span, format!("`{}` has no field `{}`", shown, field.name));
                d = match field.name.as_str() {
                    "length" | "len" | "size" | "count" => d.help("use `len(x)`"),
                    _ => d.help(format!("if `{}` is a method, call it: `.{}(...)`", field.name, field.name)),
                };
                self.diags.push(d);
                (none(), Type::Unknown)
            }
        }
    }

    fn index(&mut self, e: &ast::Expr, obj: &ast::Expr, idx: &ast::Expr) -> (CExpr, Type) {
        let (ce, ty) = self.expr(obj, None);
        let ty = self.prune(&ty);
        let (want, result) = match &ty {
            Type::List(x) => (Type::Int, (**x).clone()),
            Type::Str => (Type::Int, Type::Str),
            Type::Dict(k, v) => ((**k).clone(), (**v).clone()),
            Type::Tuple(ts) => {
                let (ic, _) = self.expr(idx, Some(&Type::Int));
                return match ic {
                    CExpr::Const(Value::Int(i)) => {
                        let n = ts.len() as i64;
                        let j = if i < 0 { i + n } else { i };
                        if j < 0 || j >= n {
                            self.err("E0324", idx.span, format!("tuple index {} is out of range for a tuple of {} elements", i, n));
                            (none(), Type::Unknown)
                        } else {
                            (CExpr::Index(boxed(ce), boxed(CExpr::Const(Value::Int(j))), e.span), ts[j as usize].clone())
                        }
                    }
                    _ => {
                        self.diags.push(Diag::error("E0324", idx.span, "tuples can only be indexed with a constant").help("use a list if you need to index with a variable"));
                        (none(), Type::Unknown)
                    }
                };
            }
            Type::Json => {
                let (ic, ity) = self.expr(idx, None);
                if !matches!(self.prune(&ity), Type::Str | Type::Int | Type::Unknown) {
                    self.mismatch(idx.span, &ity, &Type::Str, "JSON index");
                }
                return (CExpr::Index(boxed(ce), boxed(ic), e.span), Type::Json);
            }
            Type::Unknown => {
                let _ = self.expr(idx, None);
                return (none(), Type::Unknown);
            }
            Type::Option(_) => {
                let _ = self.expr(idx, None);
                self.diags.push(Diag::error("E0314", obj.span, "this value may be `None`; cannot index it").help("test it first (`if x is not None:`) or use `.unwrap_or(default)`"));
                return (none(), Type::Unknown);
            }
            Type::Result(_) => {
                let _ = self.expr(idx, None);
                self.diags.push(Diag::error("E0314", obj.span, "this is a `Result`; unwrap it before indexing").help("add `?` after the call").fix("add `?`", obj.span.end(), "?", self.in_result_fn()));
                return (none(), Type::Unknown);
            }
            Type::Var(_) => {
                let _ = self.expr(idx, None);
                self.diags.push(Diag::error("E0311", obj.span, "cannot infer the type of this value before it is indexed").help("annotate the variable where it is created, e.g. `xs: list[int] = []`"));
                return (none(), Type::Unknown);
            }
            other => {
                let _ = self.expr(idx, None);
                let shown = self.show(&other);
                self.err("E0301", obj.span, format!("a `{}` cannot be indexed", shown));
                return (none(), Type::Unknown);
            }
        };
        let (ic, ity) = self.expr(idx, Some(&want));
        let ic = self.coerce(ic, &ity, &want, idx.span, "index");
        (CExpr::Index(boxed(ce), boxed(ic), e.span), result)
    }

    fn slice(&mut self, e: &ast::Expr, obj: &ast::Expr, a: Option<&ast::Expr>, b: Option<&ast::Expr>, c: Option<&ast::Expr>) -> (CExpr, Type) {
        let (ce, ty) = self.expr(obj, None);
        let ty = self.prune(&ty);
        if !matches!(ty, Type::List(_) | Type::Str | Type::Unknown) {
            let shown = self.show(&ty);
            self.err("E0301", obj.span, format!("a `{}` cannot be sliced", shown));
        }
        let part = |ck: &mut Checker<'a>, x: Option<&ast::Expr>| -> Option<Box<CExpr>> {
            x.map(|x| {
                let (xc, xt) = ck.expr(x, Some(&Type::Int));
                boxed(ck.coerce(xc, &xt, &Type::Int, x.span, "slice bound"))
            })
        };
        let lo = part(self, a);
        let hi = part(self, b);
        let step = part(self, c);
        (CExpr::Slice(boxed(ce), lo, hi, step, e.span), ty)
    }

    // ------------------------------------------------------ operators

    #[allow(clippy::too_many_arguments)]
    pub fn binary_typed(&mut self, op: BinOp, l: CExpr, lt: Type, r: CExpr, rt: Type, span: Span, lspan: Span, rspan: Span) -> (CExpr, Type) {
        let mut lt = self.prune(&lt);
        let mut rt = self.prune(&rt);
        if matches!(lt, Type::Unknown) || matches!(rt, Type::Unknown) {
            return (none(), Type::Unknown);
        }
        if matches!(lt, Type::Var(_)) && !matches!(rt, Type::Var(_)) {
            self.unify(&lt, &rt);
            lt = rt.clone();
        } else if matches!(rt, Type::Var(_)) && !matches!(lt, Type::Var(_)) {
            self.unify(&rt, &lt);
            rt = lt.clone();
        }
        let bin = |l: CExpr, r: CExpr| CExpr::Bin(op, boxed(l), boxed(r), span);
        let fl = |c: CExpr, t: &Type| -> CExpr {
            if *t == Type::Int {
                match c {
                    CExpr::Const(Value::Int(i)) => CExpr::Const(Value::Float(i as f64)),
                    other => CExpr::ToFloat(boxed(other)),
                }
            } else {
                c
            }
        };
        use BinOp::*;
        match (op, &lt, &rt) {
            (Add | Sub | Mul | FloorDiv | Mod | Pow, Type::Int, Type::Int) => (bin(l, r), Type::Int),
            (Add | Sub | Mul | Div | FloorDiv | Mod | Pow, Type::Int | Type::Float, Type::Int | Type::Float) => (bin(fl(l, &lt), fl(r, &rt)), Type::Float),
            (Add, Type::Str, Type::Str) => (bin(l, r), Type::Str),
            (Add, Type::List(a), Type::List(b)) => {
                if !self.unify(a, b) {
                    let (x, y) = (self.show(&lt), self.show(&rt));
                    self.err("E0316", span, format!("cannot concatenate `{}` and `{}`", x, y));
                }
                (bin(l, r), lt.clone())
            }
            (Add, Type::Tuple(a), Type::Tuple(b)) => {
                let mut ts = a.to_vec();
                ts.extend(b.iter().cloned());
                (bin(l, r), Type::tuple(ts))
            }
            (Mul, Type::Str, Type::Int) | (Mul, Type::List(_), Type::Int) => (bin(l, r), lt.clone()),
            (Mul, Type::Int, Type::Str) | (Mul, Type::Int, Type::List(_)) => (bin(r, l), rt.clone()),
            (BitAnd | BitOr | BitXor | Shl | Shr, Type::Int, Type::Int) => (bin(l, r), Type::Int),
            (BitAnd | BitOr | BitXor, Type::Bool, Type::Bool) => (bin(l, r), Type::Bool),
            (BitAnd | BitOr | BitXor | Sub, Type::Set(a), Type::Set(b)) => {
                if !self.unify(a, b) {
                    let (x, y) = (self.show(&lt), self.show(&rt));
                    self.err("E0316", span, format!("cannot combine `{}` and `{}`", x, y));
                }
                (bin(l, r), lt.clone())
            }
            (BitOr, Type::Dict(k1, v1), Type::Dict(k2, v2)) => {
                if !(self.unify(k1, k2) && self.unify(v1, v2)) {
                    let (x, y) = (self.show(&lt), self.show(&rt));
                    self.err("E0316", span, format!("cannot merge `{}` and `{}`", x, y));
                }
                (bin(l, r), lt.clone())
            }
            _ => {
                let (x, y) = (self.show(&lt), self.show(&rt));
                let mut d = Diag::error("E0316", span, format!("operator `{}` is not defined for `{}` and `{}`", op.symbol(), x, y));
                d = match (op, &lt, &rt) {
                    (Mod, Type::Str, _) => d.help("printf-style `%` formatting is not supported; use an f-string: f\"{value}\""),
                    (Add, Type::Str, Type::Int | Type::Float | Type::Bool) => d.help("convert the number with `str(...)`, or use an f-string").fix_edits(
                        "wrap in `str(...)`",
                        vec![Edit { span: rspan.start(), text: "str(".into() }, Edit { span: rspan.end(), text: ")".into() }],
                        true,
                    ),
                    (Add, Type::Int | Type::Float | Type::Bool, Type::Str) => d.help("convert the number with `str(...)`, or use an f-string").fix_edits(
                        "wrap in `str(...)`",
                        vec![Edit { span: lspan.start(), text: "str(".into() }, Edit { span: lspan.end(), text: ")".into() }],
                        true,
                    ),
                    (_, Type::Option(_), _) | (_, _, Type::Option(_)) => d.help("one operand may be `None`; test it first or use `.unwrap_or(default)`"),
                    (_, Type::Result(_), _) => d.help("the left operand is a `Result`; unwrap it with `?` first").fix("add `?`", lspan.end(), "?", self.in_result_fn()),
                    (_, _, Type::Result(_)) => d.help("the right operand is a `Result`; unwrap it with `?` first").fix("add `?`", rspan.end(), "?", self.in_result_fn()),
                    (_, Type::Var(_), _) | (_, _, Type::Var(_)) => d.help("the operand's type is not known yet; annotate the variable where it is created"),
                    _ => d,
                };
                self.diags.push(d);
                (none(), Type::Unknown)
            }
        }
    }

    fn compare(&mut self, e: &ast::Expr, left: &ast::Expr, rest: &[(CmpOp, ast::Expr)]) -> (CExpr, Type) {
        if rest.len() == 1 {
            let (op, right) = &rest[0];
            let ce = self.compare_expr(left, *op, right, e.span);
            return (ce, Type::Bool);
        }
        // Chain: a < b < c  =>  (a < tmp:=b) and (tmp < c)
        let (mut prev, mut prev_ty) = self.expr(left, None);
        let mut prev_span = left.span;
        let mut acc: Option<CExpr> = None;
        for (i, (op, right)) in rest.iter().enumerate() {
            let (rc, rty) = self.expr(right, Some(&prev_ty));
            let last = i == rest.len() - 1;
            let (rc_use, next) = if last {
                (rc, none())
            } else {
                let tmp = self.f.alloc_slot_ty(rty.clone());
                (CExpr::Tee(tmp, boxed(rc)), CExpr::Local(tmp))
            };
            let part = self.compare_values(*op, prev, prev_ty.clone(), prev_span, rc_use, rty.clone(), right.span, e.span);
            acc = Some(match acc {
                None => part,
                Some(a) => CExpr::And(boxed(a), boxed(part)),
            });
            prev = next;
            prev_ty = rty;
            prev_span = right.span;
        }
        (acc.unwrap_or(CExpr::Const(Value::Bool(true))), Type::Bool)
    }

    fn compare_expr(&mut self, left: &ast::Expr, op: CmpOp, right: &ast::Expr, span: Span) -> CExpr {
        match op {
            CmpOp::In | CmpOp::NotIn => {
                let (item, container) = self.membership_parts(left, right);
                CExpr::In(boxed(item), boxed(container), op == CmpOp::NotIn)
            }
            _ => {
                let (op, l, r) = self.compare_parts(left, op, right, span);
                CExpr::Cmp(op, boxed(l), boxed(r))
            }
        }
    }

    /// Elaborate both sides of `left <op> right` (op is not a membership test).
    pub fn compare_parts(&mut self, left: &ast::Expr, op: CmpOp, right: &ast::Expr, span: Span) -> (CmpOp, CExpr, CExpr) {
        let (l, lt) = self.expr(left, None);
        let (r, rt) = self.expr(right, Some(&lt));
        self.compare_coerce(op, l, lt, left.span, r, rt, right.span, span)
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_values(&mut self, op: CmpOp, l: CExpr, lt: Type, lspan: Span, r: CExpr, rt: Type, rspan: Span, span: Span) -> CExpr {
        match op {
            CmpOp::In | CmpOp::NotIn => {
                let item = self.membership_item(l, &lt, lspan, &rt, rspan);
                CExpr::In(boxed(item), boxed(r), op == CmpOp::NotIn)
            }
            _ => {
                let (op, l, r) = self.compare_coerce(op, l, lt, lspan, r, rt, rspan, span);
                CExpr::Cmp(op, boxed(l), boxed(r))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_coerce(&mut self, op: CmpOp, l: CExpr, lt: Type, lspan: Span, r: CExpr, rt: Type, rspan: Span, span: Span) -> (CmpOp, CExpr, CExpr) {
        let lt = self.prune(&lt);
        let rt = self.prune(&rt);
        let mut op = op;
        if matches!(op, CmpOp::Is | CmpOp::IsNot) {
            let eq = if op == CmpOp::Is { CmpOp::Eq } else { CmpOp::Ne };
            if !matches!(lt, Type::NoneT) && !matches!(rt, Type::NoneT | Type::Bool) {
                let sym = if op == CmpOp::Is { "==" } else { "!=" };
                self.diags.push(
                    Diag::error("E0312", span, format!("`{}` compares identity, which Iris values do not have", op.symbol()))
                        .help("values are compared by content")
                        .fix(format!("use `{}`", sym), Span::new(span.file, lspan.hi, rspan.lo), format!(" {} ", sym), true),
                );
            }
            op = eq;
        }
        if matches!(lt, Type::Unknown) || matches!(rt, Type::Unknown) {
            return (op, l, r);
        }
        let fl = |c: CExpr| match c {
            CExpr::Const(Value::Int(i)) => CExpr::Const(Value::Float(i as f64)),
            other => CExpr::ToFloat(boxed(other)),
        };
        match op {
            CmpOp::Eq | CmpOp::Ne => {
                match (&lt, &rt) {
                    (Type::NoneT, Type::NoneT) => {}
                    (Type::NoneT, other) | (other, Type::NoneT) => {
                        if !matches!(other, Type::Option(_) | Type::Json | Type::Var(_)) {
                            let shown = self.show(&other);
                            self.diags.push(
                                Diag::error("E0317", span, format!("this comparison with `None` is always {}: the value is a `{}`, which is never `None`", if op == CmpOp::Eq { "False" } else { "True" }, shown))
                                    .help(format!("if it can be absent, declare it as `{}?`; otherwise remove the check", shown)),
                            );
                        }
                    }
                    (Type::Int, Type::Float) => return (op, fl(l), r),
                    (Type::Float, Type::Int) => return (op, l, fl(r)),
                    (Type::Option(a), b) if !matches!(b, Type::Option(_)) => {
                        let a = (**a).clone();
                        if self.join(&a, b).is_none() {
                            self.cmp_mismatch(span, &lt, &rt);
                        }
                    }
                    (a, Type::Option(b)) if !matches!(a, Type::Option(_)) => {
                        let b = (**b).clone();
                        if self.join(a, &b).is_none() {
                            self.cmp_mismatch(span, &lt, &rt);
                        }
                    }
                    (Type::Json, other) | (other, Type::Json) if self.json_compatible(other) => {}
                    // "some shape" may well be this circle.
                    (Type::Iface(i), other @ (Type::Class(..) | Type::Enum(..))) | (other @ (Type::Class(..) | Type::Enum(..)), Type::Iface(i)) => {
                        if self.conforms(other, *i).is_err() {
                            self.cmp_mismatch(span, &lt, &rt);
                        }
                    }
                    _ => {
                        if !self.unify(&lt, &rt) {
                            self.cmp_mismatch(span, &lt, &rt);
                        }
                    }
                }
                (op, l, r)
            }
            _ => {
                match (&lt, &rt) {
                    (Type::Int, Type::Int) | (Type::Float, Type::Float) | (Type::Str, Type::Str) => {}
                    (Type::Int, Type::Float) => return (op, fl(l), r),
                    (Type::Float, Type::Int) => return (op, l, fl(r)),
                    (Type::List(_), Type::List(_)) | (Type::Tuple(_), Type::Tuple(_)) | (Type::Var(_), _) | (_, Type::Var(_)) | (Type::Param(_), Type::Param(_)) => {
                        if !self.unify(&lt, &rt) {
                            self.cmp_mismatch(span, &lt, &rt);
                        }
                    }
                    (Type::Enum(a, _), Type::Enum(b, _)) if a == b => {
                        if !self.unify(&lt, &rt) {
                            self.cmp_mismatch(span, &lt, &rt);
                        }
                    }
                    _ => {
                        let (x, y) = (self.show(&lt), self.show(&rt));
                        let mut d = Diag::error("E0316", span, format!("`{}` is not defined between `{}` and `{}`", op.symbol(), x, y));
                        if matches!(lt, Type::Option(_)) || matches!(rt, Type::Option(_)) {
                            d = d.help("one side may be `None`; test it first or use `.unwrap_or(default)`");
                        } else if matches!(lt, Type::Result(_)) {
                            d = d.help("the left side is a `Result`; unwrap it with `?` first").fix("add `?`", lspan.end(), "?", self.in_result_fn());
                        } else if matches!(rt, Type::Result(_)) {
                            d = d.help("the right side is a `Result`; unwrap it with `?` first").fix("add `?`", rspan.end(), "?", self.in_result_fn());
                        } else if matches!((&lt, &rt), (Type::Str, Type::Int | Type::Float) | (Type::Int | Type::Float, Type::Str)) {
                            d = d.help("convert the text to a number first: `int(s)?` or `float(s)?`");
                        }
                        self.diags.push(d);
                    }
                }
                (op, l, r)
            }
        }
    }

    fn cmp_mismatch(&mut self, span: Span, lt: &Type, rt: &Type) {
        let (x, y) = (self.show(lt), self.show(rt));
        let mut d = Diag::error("E0318", span, format!("cannot compare `{}` with `{}`: values of different types are never equal", x, y));
        if matches!(self.prune(lt), Type::Result(_)) || matches!(self.prune(rt), Type::Result(_)) {
            d = d.help("one side is a `Result`; unwrap it with `?` first");
        } else if matches!((self.prune(lt), self.prune(rt)), (Type::Str, Type::Int) | (Type::Int, Type::Str)) {
            d = d.help("convert one side: `str(n)` or `int(s)?`");
        }
        self.diags.push(d);
    }

    /// Elaborate `item in container`.
    pub fn membership_parts(&mut self, item: &ast::Expr, container: &ast::Expr) -> (CExpr, CExpr) {
        let (cc, cty) = self.expr(container, None);
        let want = self.membership_elem(&cty, container.span);
        let (ic, ity) = self.expr(item, want.as_ref());
        let ic = match want {
            Some(w) => self.coerce(ic, &ity, &w, item.span, "left side of `in`"),
            None => ic,
        };
        (ic, cc)
    }

    fn membership_elem(&mut self, cty: &Type, span: Span) -> Option<Type> {
        match self.prune(cty) {
            Type::List(x) | Type::Set(x) => Some((*x).clone()),
            Type::Dict(k, _) => Some((*k).clone()),
            Type::Str => Some(Type::Str),
            Type::Json | Type::Unknown | Type::Tuple(_) => None,
            Type::Option(_) => {
                self.diags.push(Diag::error("E0314", span, "this value may be `None`; cannot test membership").help("test it first or use `.unwrap_or(default)`"));
                None
            }
            other => {
                let shown = self.show(&other);
                self.err("E0316", span, format!("`in` needs a list, set, dict or str on the right, found `{}`", shown));
                None
            }
        }
    }

    fn membership_item(&mut self, ic: CExpr, ity: &Type, ispan: Span, cty: &Type, cspan: Span) -> CExpr {
        match self.membership_elem(cty, cspan) {
            Some(w) => self.coerce(ic, ity, &w, ispan, "left side of `in`"),
            None => ic,
        }
    }

    /// `a and b` / `a or b` in value position.
    fn bool_op(&mut self, e: &ast::Expr, a: &ast::Expr, b: &ast::Expr, is_and: bool) -> (CExpr, Type) {
        // Peek at the operand types without committing diagnostics twice: boolean tests go through `cond`.
        if is_and {
            let (c, _, _) = self.cond(e);
            return (c, Type::Bool);
        }
        let checkpoint = self.diags.len();
        let slots = self.f.nslots;
        let (lc, lt) = self.expr(a, None);
        let lt = self.prune(&lt);
        if !is_and {
            match &lt {
                Type::Option(inner) => {
                    // `maybe or default`: only `None` falls through (a present 0 or "" is kept).
                    let inner = (**inner).clone();
                    let (rc, rt) = self.expr(b, Some(&inner));
                    if !matches!(self.prune(&rt), Type::Option(_) | Type::NoneT) {
                        if let Ok(rc2) = self.try_coerce(rc.clone(), &rt, &inner) {
                            return (CExpr::Coalesce(boxed(lc), boxed(rc2)), inner);
                        }
                    }
                    let opt = Type::option(inner);
                    let rc = self.coerce(rc, &rt, &opt, b.span, "right side of `or`");
                    return (CExpr::Coalesce(boxed(lc), boxed(rc)), opt);
                }
                Type::Str | Type::List(_) | Type::Dict(..) | Type::Set(_) => {
                    let (rc, rt) = self.expr(b, Some(&lt));
                    let rc = self.coerce(rc, &rt, &lt, b.span, "right side of `or`");
                    return (CExpr::OrElse(boxed(lc), boxed(rc)), lt);
                }
                _ => {}
            }
        }
        // Plain boolean logic: redo through `cond` so narrowing and messages are uniform.
        self.diags.truncate(checkpoint);
        self.f.nslots = slots.max(self.f.nslots);
        let _ = lc;
        let (c, _, _) = self.cond(e);
        (c, Type::Bool)
    }

    fn truthy_of(&mut self, ce: CExpr, ty: &Type, span: Span) -> CExpr {
        let ty = self.prune(ty);
        match &ty {
            Type::Bool | Type::Unknown | Type::Never => ce,
            Type::Str | Type::List(_) | Type::Dict(..) | Type::Set(_) | Type::Json => CExpr::Truthy(boxed(ce)),
            Type::Option(inner) => match self.prune(inner) {
                Type::Class(..) | Type::Enum(..) | Type::Iface(_) | Type::Tuple(_) | Type::Fn(..) | Type::Task(_) | Type::Result(_) | Type::Var(_) | Type::Unknown => CExpr::Truthy(boxed(ce)),
                other => {
                    let shown = self.show(&other);
                    self.diags.push(
                        Diag::error("E0313", span, format!("ambiguous truth test on a `{}?`: is an empty/zero value true or false?", shown))
                            .help("say what you mean: `x is not None`, or compare the value explicitly")
                            .fix("test for `None`", span.end(), " is not None", false),
                    );
                    CExpr::Truthy(boxed(ce))
                }
            },
            Type::Int | Type::Float => {
                self.diags.push(
                    Diag::error("E0313", span, "a number is not a condition")
                        .help("compare it explicitly")
                        .fix("compare with zero", span.end(), " != 0", true),
                );
                CExpr::Truthy(boxed(ce))
            }
            Type::Var(_) => {
                self.unify(&ty, &Type::Bool);
                ce
            }
            Type::Result(_) => {
                self.diags.push(Diag::error("E0313", span, "a `Result` is not a condition").help("use `.is_ok()` / `.is_err()`, or `match` on it"));
                ce
            }
            other => {
                let shown = self.show(&other);
                self.diags.push(Diag::error("E0313", span, format!("a `{}` is not a condition (it would always be true)", shown)).help("conditions must be `bool`; compare the value or test a field"));
                ce
            }
        }
    }

    /// Elaborate a condition. Returns the bool expression plus the type facts
    /// that hold when it is true / false (for narrowing `T?` variables).
    pub fn cond(&mut self, e: &ast::Expr) -> (CExpr, Narrows, Narrows) {
        match &e.kind {
            ExprKind::Not(x) => {
                let (c, t, f) = self.cond(x);
                (CExpr::Not(boxed(c)), f, t)
            }
            ExprKind::And(a, b) => {
                let (ca, ta, _) = self.cond(a);
                let saved = self.f.narrowed.clone();
                self.apply_narrows(&ta);
                let (cb, tb, _) = self.cond(b);
                self.f.narrowed = saved;
                self.f.narrowed.resize(self.f.assigned.len(), None);
                let mut t = ta;
                t.extend(tb);
                (CExpr::And(boxed(ca), boxed(cb)), t, Vec::new())
            }
            ExprKind::Or(a, b) => {
                let (ca, _, fa) = self.cond(a);
                let saved = self.f.narrowed.clone();
                self.apply_narrows(&fa);
                let (cb, _, fb) = self.cond(b);
                self.f.narrowed = saved;
                self.f.narrowed.resize(self.f.assigned.len(), None);
                let mut f = fa;
                f.extend(fb);
                (CExpr::Or(boxed(ca), boxed(cb)), Vec::new(), f)
            }
            ExprKind::Compare(left, rest) if rest.len() == 1 && matches!(rest[0].1.kind, ExprKind::None) && matches!(rest[0].0, CmpOp::Is | CmpOp::IsNot | CmpOp::Eq | CmpOp::Ne) => {
                let op = rest[0].0;
                let is_eq = matches!(op, CmpOp::Is | CmpOp::Eq);
                let mut narrow: Narrows = Vec::new();
                if let ExprKind::Name(n) = &left.kind {
                    if let Some(var) = self.f.vars.get(n).cloned() {
                        if var.kind != VarKind::Capture {
                            if let Type::Option(inner) = self.prune(&var.ty) {
                                narrow.push((n.clone(), (*inner).clone()));
                            }
                        }
                    }
                }
                // Evaluate with the declared (un-narrowed) type so re-checks are not flagged as "never None".
                let saved = self.f.narrowed.clone();
                if let ExprKind::Name(n) = &left.kind {
                    if let Some(var) = self.f.vars.get(n) {
                        let idx = var.idx;
                        self.f.narrowed[idx] = None;
                    }
                }
                let (c, _) = self.compare(e, left, rest);
                self.f.narrowed = saved;
                self.f.narrowed.resize(self.f.assigned.len(), None);
                if is_eq {
                    (c, Vec::new(), narrow)
                } else {
                    (c, narrow, Vec::new())
                }
            }
            ExprKind::Name(n) => {
                let mut narrow: Narrows = Vec::new();
                if let Some(var) = self.f.vars.get(n).cloned() {
                    if self.f.narrowed[var.idx].is_none() && var.kind != VarKind::Capture {
                        if let Type::Option(inner) = self.prune(&var.ty) {
                            narrow.push((n.clone(), (*inner).clone()));
                        }
                    }
                }
                let (ce, ty) = self.expr(e, None);
                let c = self.truthy_of(ce, &ty, e.span);
                (c, narrow, Vec::new())
            }
            _ => {
                let (ce, ty) = self.expr(e, Some(&Type::Bool));
                let c = self.truthy_of(ce, &ty, e.span);
                (c, Vec::new(), Vec::new())
            }
        }
    }

    // --------------------------------------------------------- f-strings

    fn fstring(&mut self, parts: &[ast::FPart]) -> (CExpr, Type) {
        let mut out = Vec::new();
        for p in parts {
            match p {
                ast::FPart::Lit(s) => out.push(FPartC::Lit(s.clone())),
                ast::FPart::Expr { expr, conv, spec } => {
                    let (mut ce, ty) = self.expr(expr, None);
                    let ty = self.prune(&ty);
                    let parsed = match spec {
                        Some(s) if !s.is_empty() => match parse_fmt_spec(s) {
                            Ok(fs) => Some(fs),
                            Err(msg) => {
                                self.diags.push(Diag::error("E0325", expr.span, format!("invalid format spec `{}`: {}", s, msg)).help("examples: `{x:.2f}`, `{n:>8}`, `{n:05d}`, `{x:,}`, `{p:.1%}`"));
                                None
                            }
                        },
                        _ => None,
                    };
                    if let Some(fs) = &parsed {
                        match fs.ty {
                            Some('f') | Some('e') | Some('g') | Some('%') | Some('F') | Some('E') | Some('G') => match &ty {
                                Type::Float => {}
                                Type::Int => ce = CExpr::ToFloat(boxed(ce)),
                                Type::Unknown => {}
                                other => {
                                    let shown = self.show(&other);
                                    self.err("E0325", expr.span, format!("format `{}` needs a number, found `{}`", fs.ty.unwrap(), shown));
                                }
                            },
                            Some('d') | Some('x') | Some('X') | Some('b') | Some('o') => {
                                if !matches!(ty, Type::Int | Type::Bool | Type::Unknown) {
                                    let shown = self.show(&ty);
                                    let mut d = Diag::error("E0325", expr.span, format!("format `{}` needs an `int`, found `{}`", fs.ty.unwrap(), shown));
                                    if ty == Type::Float {
                                        d = d.help("use `.0f` to print a float without decimals, or convert with `int(x)`");
                                    }
                                    self.diags.push(d);
                                }
                            }
                            _ => {}
                        }
                    }
                    out.push(FPartC::Expr(ce, *conv == Some('r'), parsed));
                }
            }
        }
        (CExpr::FStr(out), Type::Str)
    }

    // ------------------------------------------------------------- `?`

    fn try_expr(&mut self, e: &ast::Expr, x: &ast::Expr) -> (CExpr, Type) {
        let (ce, ty) = self.expr(x, None);
        let ty = self.prune(&ty);
        let fn_ret = self.prune(&self.f.ret.clone());
        let q = Span::new(e.span.file, x.span.hi, e.span.hi);
        match &ty {
            Type::Result(inner) => {
                if self.f.kind == CtxKind::Lambda || self.f.kind == CtxKind::Goal || self.f.kind == CtxKind::Const {
                    self.diags.push(Diag::error("E0321", q, "`?` cannot be used here").help("use `.unwrap_or(default)`, or move the code into a function that returns `Result[...]`"));
                } else if !matches!(fn_ret, Type::Result(_) | Type::Unknown) {
                    let fid = self.f.fid as usize;
                    let sig = &self.sigs[fid];
                    let mut d = Diag::error("E0321", q, "`?` propagates an error to the caller, so the enclosing function must return `Result[...]`");
                    if sig.has_ret {
                        let old = self.sources.snippet(sig.ret_span).to_string();
                        d = d.fix(format!("change the return type to `Result[{}]`", old), sig.ret_span, format!("Result[{}]", old), false);
                    } else {
                        d = d.fix("declare `-> Result[None]`", sig.ret_span, " -> Result[None]", false);
                    }
                    self.diags.push(d.help("or handle the error here with `match`, `.unwrap_or(default)`, or `.unwrap()`"));
                }
                (CExpr::Try(boxed(ce), TryKind::Result), (**inner).clone())
            }
            Type::Option(inner) => {
                if !matches!(fn_ret, Type::Option(_) | Type::Unknown) || self.f.kind == CtxKind::Lambda {
                    self.diags.push(
                        Diag::error("E0321", q, "`?` on an optional value returns `None` from the function, so the function must return an optional type")
                            .help("test the value (`if x is not None:`) or use `.unwrap_or(default)`"),
                    );
                }
                (CExpr::Try(boxed(ce), TryKind::Option), (**inner).clone())
            }
            Type::Unknown => (ce, Type::Unknown),
            other => {
                let shown = self.show(&other);
                self.diags.push(Diag::error("E0321", q, format!("`?` applies to a `Result` or optional value, but this is a `{}`", shown)).fix("remove `?`", q, "", true));
                (ce, ty.clone())
            }
        }
    }

    // ---------------------------------------------------------- lambdas

    fn lambda(&mut self, e: &ast::Expr, params: &[ast::Ident], body: &ast::Expr, expect: Option<&Type>) -> (CExpr, Type) {
        let (want_params, want_ret): (Option<Vec<Type>>, Option<Type>) = match expect.map(|t| self.strip_wrappers(t)) {
            Some(Type::Fn(ps, r)) if ps.len() == params.len() => (Some(ps.to_vec()), Some((*r).clone())),
            Some(Type::Fn(ps, _)) => {
                self.err("E0304", e.span, format!("this function takes {} parameter(s), but {} are expected here", params.len(), ps.len()));
                (None, None)
            }
            _ => (None, None),
        };
        let param_tys: Vec<Type> = match want_params {
            Some(ps) => ps,
            None => params.iter().map(|_| self.fresh()).collect(),
        };
        let m = self.f.module;
        let mut sig = FnSig {
            name: "<lambda>".to_string(),
            ntparams: 0,
            tparam_names: Vec::new(),
            params: Vec::new(),
            ret: Type::NoneT,
            declared_fx: 0,
            has_uses: false,
            uses_span: e.span,
            builtin: None,
            is_method: false,
            def: None,
            module: m,
            owner: Owner::None,
            span: e.span,
            is_root: true,
            has_ret: true,
            ret_span: e.span,
            is_abstract: false,
        };
        for (p, t) in params.iter().zip(param_tys.iter()) {
            sig.params.push(SigParam { name: p.name.clone(), ty: t.clone(), default: None, default_ast: None, is_mut: false, span: p.span });
        }
        let fid = self.fns.len() as FnId;
        self.fns.push(Function { name: "<lambda>".to_string(), span: e.span, ..Function::default() });
        self.sigs.push(sig);
        self.fx_direct.push(0);
        self.callees.push(Vec::new());
        let ret_hint = want_ret.clone().unwrap_or(Type::NoneT);
        let ctx = FnCtx::new(fid, CtxKind::Lambda, m, ret_hint);
        let parent = std::mem::replace(&mut self.f, ctx);
        self.f.tparams = parent.tparams.clone();
        self.f.self_ty = parent.self_ty.clone();
        self.f.parent = Some(Box::new(parent));
        for (p, t) in params.iter().zip(param_tys.iter()) {
            self.declare_var(&p.name, t.clone(), VarKind::Param, p.span, None);
            self.mark_assigned(&p.name);
        }
        let (bc, bt) = self.expr(body, want_ret.as_ref());
        let (bc, ret_ty) = match &want_ret {
            Some(w) if !matches!(self.prune(w), Type::Var(_)) => (self.coerce(bc, &bt, w, body.span, "lambda result"), w.clone()),
            Some(w) => {
                self.unify(w, &bt);
                (bc, bt)
            }
            None => (bc, bt),
        };
        let nslots = self.f.nslots;
        let done = std::mem::replace(&mut self.f, FnCtx::new(0, CtxKind::Const, m, Type::NoneT));
        let slot_types = done.slot_types.clone();
        let capture_slots: Vec<u32> = done.captures.iter().map(|(s, _)| *s).collect();
        let captures: Vec<CExpr> = done.captures.iter().map(|(_, c)| c.clone()).collect();
        self.f = *done.parent.unwrap();
        {
            let f = &mut self.fns[fid as usize];
            f.body = vec![CStmt::Return(Some(bc))];
            f.nslots = nslots;
            f.slot_types = slot_types;
            f.capture_slots = capture_slots;
            f.params = params.iter().zip(param_tys.iter()).map(|(p, t)| ParamInfo { name: p.name.clone(), ty: t.clone(), is_mut: false }).collect();
            f.ret = ret_ty.clone();
        }
        self.add_callee(fid);
        (CExpr::Closure(fid, captures), Type::func(param_tys, ret_ty))
    }

    // ---------------------------------------------------- comprehensions

    /// Enter a comprehension scope: bind the clause targets to fresh variables.
    pub fn comp_enter(&mut self, clauses: &[ast::CompClause]) -> (Vec<CClause>, CompScope) {
        let mut shadowed: Vec<(String, Option<VarInfo>)> = Vec::new();
        let mut cclauses = Vec::new();
        let saved_narrow = self.f.narrowed.clone();
        for c in clauses {
            let (it, ity) = self.expr(&c.iter, None);
            let elem = self.iter_elem(&ity, c.iter.span);
            let mut names = HashSet::new();
            collect_target_names(&c.target, &mut names);
            for n in names {
                let old = self.f.vars.remove(&n);
                shadowed.push((n, old));
            }
            let pat = self.bind_target(&c.target, &elem, VarKind::Local, None, true);
            let mut conds = Vec::new();
            for x in &c.conds {
                let (cc, t, _) = self.cond(x);
                self.apply_narrows(&t);
                conds.push(cc);
            }
            cclauses.push(CClause { pat, iter: it, conds });
        }
        (cclauses, CompScope { shadowed, saved_narrow })
    }

    /// Leave a comprehension scope, restoring shadowed variables.
    pub fn comp_exit(&mut self, scope: CompScope) {
        for (n, old) in scope.shadowed.into_iter().rev() {
            self.f.vars.remove(&n);
            if let Some(v) = old {
                self.f.vars.insert(n, v);
            }
        }
        self.f.narrowed = scope.saved_narrow;
        self.f.narrowed.resize(self.f.assigned.len(), None);
    }

    fn comprehension(&mut self, kind: CompKind, elt: &ast::Expr, val: Option<&ast::Expr>, clauses: &[ast::CompClause], expect: Option<&Type>) -> (CExpr, Type) {
        let (cclauses, scope) = self.comp_enter(clauses);
        let hint = expect.map(|t| self.strip_wrappers(t));
        let result = match kind {
            CompKind::List | CompKind::Set => {
                let want = match &hint {
                    Some(Type::List(x)) if kind == CompKind::List => Some((**x).clone()),
                    Some(Type::Set(x)) if kind == CompKind::Set => Some((**x).clone()),
                    _ => None,
                };
                let (ec, et) = self.expr(elt, want.as_ref());
                let (ec, et) = match want {
                    Some(w) => (self.coerce(ec, &et, &w, elt.span, "element"), w),
                    None => (ec, et),
                };
                let ty = if kind == CompKind::List { Type::list(et) } else { Type::set(et) };
                (CExpr::Comp(Box::new(Comp { kind, elt: ec, val: None, clauses: cclauses })), ty)
            }
            CompKind::Dict => {
                let want = match &hint {
                    Some(Type::Dict(k, v)) => Some(((**k).clone(), (**v).clone())),
                    _ => None,
                };
                let (kc, kt) = self.expr(elt, want.as_ref().map(|w| &w.0));
                let v = val.unwrap();
                let (vc, vt) = self.expr(v, want.as_ref().map(|w| &w.1));
                let (kc, kt, vc, vt) = match want {
                    Some((wk, wv)) => (self.coerce(kc, &kt, &wk, elt.span, "key"), wk, self.coerce(vc, &vt, &wv, v.span, "value"), wv),
                    None => (kc, kt, vc, vt),
                };
                (CExpr::Comp(Box::new(Comp { kind, elt: kc, val: Some(vc), clauses: cclauses })), Type::dict(kt, vt))
            }
        };
        self.comp_exit(scope);
        result
    }

    // -------------------------------------------------------------- calls

    fn call(&mut self, e: &ast::Expr, func: &ast::Expr, args: &[ast::Arg], expect: Option<&Type>) -> (CExpr, Type) {
        match &func.kind {
            ExprKind::Name(name) => {
                if let Some(var) = self.f.resolve(name) {
                    let _ = var;
                    let (fc, fty) = self.expr(func, None);
                    return self.call_value(fc, fty, args, e.span);
                }
                match self.lookup_item(name) {
                    Some(Item::Fn(fid)) => self.call_fn(fid, None, args, e.span),
                    Some(Item::Class(cid)) => self.construct(cid, args, e.span, expect),
                    Some(Item::Goal(gid)) => self.call_goal(gid, args, e.span),
                    Some(Item::Variant(eid, vi)) => self.construct_variant(eid, vi, args, e.span, expect),
                    Some(Item::Global(_)) => {
                        let (fc, fty) = self.expr(func, None);
                        self.call_value(fc, fty, args, e.span)
                    }
                    Some(Item::Enum(eid)) => {
                        let name = self.meta.enums[eid as usize].name.clone();
                        self.diags.push(Diag::error("E0207", func.span, format!("enum `{}` is not callable", name)).help(format!("construct a variant: `{}.Variant(...)`", name)));
                        self.check_args_loosely(args);
                        (none(), Type::Unknown)
                    }
                    Some(Item::Iface(iid)) => {
                        let name = self.meta.ifaces[iid as usize].name.clone();
                        self.diags.push(
                            Diag::error("E0207", func.span, format!("`{}` is an interface, so there is nothing to construct", name))
                                .help(format!("build one of the classes that provide its methods; any of them can be used where a `{}` is expected", name)),
                        );
                        self.check_args_loosely(args);
                        (none(), Type::Unknown)
                    }
                    Some(Item::Module(_)) | Some(Item::Namespace(_)) => {
                        self.err("E0207", func.span, format!("`{}` is a module, not a function", name));
                        self.check_args_loosely(args);
                        (none(), Type::Unknown)
                    }
                    None => self.special_call(name, func.span, args, e.span, expect),
                }
            }
            ExprKind::Attr(obj, member) => {
                let static_name = self.sources.snippet(obj.span).to_string();
                let static_item = self.static_item(obj);
                let unbound_name = matches!(&obj.kind, ExprKind::Name(n) if self.f.resolve(n).is_none());
                if static_item.is_some() || unbound_name {
                    let n = &static_name;
                    {
                        match static_item {
                            Some(Item::Namespace(ns)) => return self.call_namespace(&ns, member, args, e.span),
                            Some(Item::Module(mi)) => {
                                return match self.modules[mi].items.get(&member.name).cloned() {
                                    Some(Item::Fn(fid)) => self.call_fn(fid, None, args, e.span),
                                    Some(Item::Class(cid)) => self.construct(cid, args, e.span, expect),
                                    Some(Item::Goal(gid)) => self.call_goal(gid, args, e.span),
                                    Some(Item::Variant(eid, vi)) => self.construct_variant(eid, vi, args, e.span, expect),
                                    _ => {
                                        let names: Vec<String> = self.modules[mi].items.keys().cloned().collect();
                                        let mut d = Diag::error("E0205", member.span, format!("module `{}` has no function `{}`", n, member.name));
                                        if let Some(s) = closest(&member.name, names.iter().map(|s| s.as_str())) {
                                            d = d.fix(format!("did you mean `{}`?", s), member.span, s, false);
                                        }
                                        self.diags.push(d);
                                        self.check_args_loosely(args);
                                        (none(), Type::Unknown)
                                    }
                                };
                            }
                            Some(Item::Enum(eid)) => {
                                let explicit = self.explicit_generic(obj);
                                let info = self.meta.enums[eid as usize].clone();
                                if let Some(vi) = info.variant_index(&member.name) {
                                    return self.construct_variant(eid, vi as u32, args, e.span, explicit.as_ref().or(expect));
                                }
                                if let Some(&fid) = info.methods.get(&member.name) {
                                    return self.call_fn(fid, None, args, e.span);
                                }
                                let names: Vec<&str> = info.variants.iter().map(|v| v.name.as_str()).collect();
                                let mut d = Diag::error("E0205", member.span, format!("enum `{}` has no variant `{}`", info.name, member.name)).help(format!("variants: {}", names.join(", ")));
                                if let Some(s) = closest(&member.name, names.iter().copied()) {
                                    d = d.fix(format!("did you mean `{}`?", s), member.span, s, false);
                                }
                                self.diags.push(d);
                                self.check_args_loosely(args);
                                return (none(), Type::Unknown);
                            }
                            Some(Item::Iface(iid)) => {
                                // `Shape.area(x)`: the same dynamic call as `x.area()`.
                                let info = self.meta.ifaces[iid as usize].clone();
                                if let Some(mi) = info.method_index(&member.name) {
                                    return self.call_fn(info.methods[mi].func, None, args, e.span);
                                }
                                self.err("E0205", member.span, format!("interface `{}` has no method `{}`", info.name, member.name));
                                self.check_args_loosely(args);
                                return (none(), Type::Unknown);
                            }
                            Some(Item::Class(cid)) => {
                                let info = self.meta.classes[cid as usize].clone();
                                if let Some(&fid) = info.methods.get(&member.name) {
                                    return self.call_fn(fid, None, args, e.span);
                                }
                                self.err("E0205", member.span, format!("class `{}` has no method `{}`", info.name, member.name));
                                self.check_args_loosely(args);
                                return (none(), Type::Unknown);
                            }
                            _ => {
                                // Common Python module calls that do not exist here.
                                let hint = match (n.as_str(), member.name.as_str()) {
                                    ("sys", "exit") => Some("use `exit(code)`"),
                                    ("os", _) | ("pathlib", _) | ("shutil", _) => Some("file access is in `fs`: `fs.read`, `fs.write`, `fs.exists`, `fs.list`, `fs.remove`, `fs.mkdir`"),
                                    ("re", _) => Some("Iris has no regex module yet; use `str` methods"),
                                    ("requests", _) => Some("use `http.get(url)?` / `http.post(url, body)?`"),
                                    ("subprocess", _) => Some("use `proc.run([...])?`"),
                                    ("datetime", _) => Some("use `time.now()`"),
                                    ("copy", _) => Some("values are copied on assignment; just write `b = a`"),
                                    _ => None,
                                };
                                if let Some(h) = hint {
                                    self.diags.push(Diag::error("E0201", obj.span, format!("undefined name `{}`", n)).help(h));
                                    self.check_args_loosely(args);
                                    return (none(), Type::Unknown);
                                }
                            }
                        }
                    }
                }
                let (rc, rty) = self.expr(obj, None);
                self.method_call(obj, rc, rty, member, args, e.span)
            }
            // `Stack[int](...)`: a generic class constructed with explicit type arguments.
            ExprKind::Index(..) if matches!(self.static_item(func), Some(Item::Class(_))) => match self.type_from_expr(func) {
                Type::Class(cid, targs) => {
                    let ty = Type::Class(cid, targs);
                    self.construct(cid, args, e.span, Some(&ty))
                }
                _ => {
                    self.check_args_loosely(args);
                    (none(), Type::Unknown)
                }
            },
            _ => {
                let (fc, fty) = self.expr(func, None);
                self.call_value(fc, fty, args, e.span)
            }
        }
    }

    /// Check argument expressions without a signature (after an error), so their own errors still surface.
    fn check_args_loosely(&mut self, args: &[ast::Arg]) {
        for a in args {
            let _ = self.expr(&a.value, None);
        }
    }

    fn call_value(&mut self, fc: CExpr, fty: Type, args: &[ast::Arg], span: Span) -> (CExpr, Type) {
        match self.prune(&fty) {
            Type::Fn(ps, ret) => {
                if args.len() != ps.len() || args.iter().any(|a| a.name.is_some()) {
                    self.err("E0304", span, format!("this function value takes {} positional argument(s), got {}", ps.len(), args.len()));
                    self.check_args_loosely(args);
                    return (none(), (*ret).clone());
                }
                let mut ces = Vec::new();
                for (a, p) in args.iter().zip(ps.iter()) {
                    let (ce, got) = self.expr(&a.value, Some(p));
                    ces.push(self.coerce(ce, &got, p, a.value.span, "argument"));
                }
                (CExpr::CallValue(boxed(fc), ces, span), (*ret).clone())
            }
            Type::Unknown => {
                self.check_args_loosely(args);
                (none(), Type::Unknown)
            }
            other => {
                let shown = self.show(&other);
                self.err("E0207", span, format!("a `{}` is not callable", shown));
                self.check_args_loosely(args);
                (none(), Type::Unknown)
            }
        }
    }

    /// Match call arguments to parameter names. Returns, per parameter, the index of the argument that fills it.
    fn match_names(&mut self, names: &[(String, bool)], args: &[ast::Arg], span: Span, what: &str) -> Vec<Option<usize>> {
        let mut assignment: Vec<Option<usize>> = vec![None; names.len()];
        let mut next = 0;
        for (ai, a) in args.iter().enumerate() {
            match &a.name {
                None => {
                    if next < names.len() {
                        assignment[next] = Some(ai);
                        next += 1;
                    } else {
                        self.err("E0304", a.value.span, format!("too many arguments: {} takes {}", what, names.len()));
                        let _ = self.expr(&a.value, None);
                    }
                }
                Some(key) => match names.iter().position(|(n, _)| n == &key.name) {
                    Some(pi) => {
                        if assignment[pi].is_some() {
                            self.err("E0305", key.span, format!("argument `{}` is given twice", key.name));
                        } else {
                            assignment[pi] = Some(ai);
                        }
                    }
                    None => {
                        let mut d = Diag::error("E0305", key.span, format!("{} has no parameter named `{}`", what, key.name));
                        if let Some(s) = closest(&key.name, names.iter().map(|(n, _)| n.as_str())) {
                            d = d.fix(format!("did you mean `{}`?", s), key.span, s, false);
                        } else {
                            d = d.help(format!("parameters: {}", names.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")));
                        }
                        self.diags.push(d);
                        let _ = self.expr(&a.value, None);
                    }
                },
            }
        }
        let missing: Vec<&str> = names.iter().zip(assignment.iter()).filter(|((_, has_default), a)| a.is_none() && !has_default).map(|((n, _), _)| n.as_str()).collect();
        if !missing.is_empty() {
            self.diags.push(
                Diag::error("E0303", span, format!("missing argument{} `{}` in call to {}", if missing.len() > 1 { "s" } else { "" }, missing.join("`, `"), what))
                    .help(format!("{} takes: {}", what, names.iter().map(|(n, d)| if *d { format!("{}=...", n) } else { n.clone() }).collect::<Vec<_>>().join(", "))),
            );
        }
        assignment
    }

    fn call_fn(&mut self, fid: FnId, recv: Option<(&ast::Expr, CExpr, Type)>, args: &[ast::Arg], span: Span) -> (CExpr, Type) {
        let sig = self.sigs[fid as usize].clone();
        let vars: Vec<Type> = (0..sig.ntparams).map(|_| self.fresh()).collect();
        let param_tys: Vec<Type> = sig.params.iter().map(|p| if sig.ntparams == 0 { p.ty.clone() } else { self.instantiate(&p.ty, &vars) }).collect();
        let ret_ty = if sig.ntparams == 0 { sig.ret.clone() } else { self.instantiate(&sig.ret, &vars) };
        let n = sig.params.len();
        let mut out: Vec<Option<CExpr>> = vec![None; n];
        let mut writebacks: Vec<(u32, Place)> = Vec::new();
        let mut first_place: Option<Place> = None;
        let mut offset = 0;
        if let Some((recv_ast, recv_ce, recv_ty)) = recv {
            if !sig.is_method || n == 0 {
                self.err("E0205", span, format!("`{}` takes no `self`; call it on the type, not on a value", sig.name));
                self.check_args_loosely(args);
                return (none(), ret_ty);
            }
            offset = 1;
            let _ = self.unify(&param_tys[0], &recv_ty);
            if sig.params[0].is_mut {
                match self.place(recv_ast) {
                    Some((place, _)) => {
                        if sig.builtin.is_some() {
                            first_place = Some(place);
                        } else {
                            writebacks.push((0, place));
                        }
                        out[0] = Some(none());
                    }
                    None => out[0] = Some(recv_ce),
                }
            } else {
                out[0] = Some(recv_ce);
            }
        } else if sig.is_method && sig.owner != Owner::None {
            // `Class.method(obj, ...)` style call: treat all parameters as explicit.
        }
        let names: Vec<(String, bool)> = sig.params.iter().skip(offset).map(|p| (p.name.clone(), p.default.is_some() || p.default_ast.is_some())).collect();
        let what = format!("`{}`", sig.name);
        let assignment = self.match_names(&names, args, span, &what);
        // A type parameter of a `ui` builder is the app's message: remember what was passed for it.
        let mut message_params: Vec<usize> = Vec::new();
        if sig.module == 0 && sig.ntparams > 0 && sig.name.starts_with("ui.") {
            for (k, slot) in assignment.iter().enumerate() {
                let (Some(ai), Some(p)) = (slot, sig.params.get(k + offset)) else { continue };
                let tp = match &p.ty {
                    Type::Param(i) => Some(*i),
                    Type::Option(inner) => match &**inner {
                        Type::Param(i) => Some(*i),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(v) = tp.and_then(|i| vars.get(i as usize)) {
                    self.ui_sinks.push(UiSink { ty: v.clone(), arg: args[*ai].value.clone(), module: self.f.module });
                    message_params.push(k + offset);
                }
            }
        }
        for pass in 0..2 {
            for (k, slot) in assignment.iter().enumerate() {
                let pi = k + offset;
                let Some(ai) = slot else { continue };
                let a = &args[*ai].value;
                let is_lambda = matches!(a.kind, ExprKind::Lambda { .. });
                if (pass == 1) != is_lambda {
                    continue;
                }
                if sig.params[pi].is_mut {
                    match self.place(a) {
                        Some((place, pty)) => {
                            if !self.unify(&pty, &param_tys[pi]) {
                                // A variable of a class may be lent to a `mut` parameter of an interface it
                                // provides: the callee can change it through its methods but never replace it
                                // (E0411), so it is still that class afterwards. Not so inside a collection.
                                let want = self.prune(&param_tys[pi]);
                                let lent = matches!(want, Type::Iface(_)) && self.is_subtype(&pty, &want);
                                if !lent {
                                    self.mismatch(a.span, &pty, &param_tys[pi], &format!("`mut` argument `{}`", sig.params[pi].name));
                                }
                            }
                            if writebacks.iter().any(|(_, p)| p.root == place.root) || first_place.as_ref().map(|p| p.root == place.root).unwrap_or(false) {
                                self.diags.push(Diag::error("E0405", a.span, "the same variable is passed to two `mut` parameters").help("a value can only be mutated through one name at a time; copy one of them first"));
                            }
                            if sig.builtin.is_some() && pi == 0 {
                                first_place = Some(place);
                            } else {
                                writebacks.push((pi as u32, place));
                            }
                            out[pi] = Some(none());
                        }
                        None => out[pi] = Some(none()),
                    }
                } else {
                    // A lambda given as a message is a value handler: it receives the element's text.
                    let handler = if is_lambda && message_params.contains(&pi) { Some(Type::func(vec![Type::Str], self.fresh())) } else { None };
                    let (ce, got) = self.expr(a, Some(handler.as_ref().unwrap_or(&param_tys[pi])));
                    let ce = self.coerce(ce, &got, &param_tys[pi], a.span, &format!("argument `{}`", sig.params[pi].name));
                    out[pi] = Some(ce);
                }
            }
        }
        for pi in offset..n {
            if out[pi].is_none() {
                out[pi] = Some(match &sig.params[pi].default {
                    Some(d) => d.clone(),
                    None => none(),
                });
            }
        }
        let ces: Vec<CExpr> = out.into_iter().map(|x| x.unwrap_or_else(none)).collect();
        self.add_callee(fid);
        match sig.builtin {
            Some(b) => match first_place {
                Some(place) => {
                    let rest: Vec<CExpr> = ces.into_iter().skip(1).collect();
                    (CExpr::CallBuiltinMut(b, place, rest, span), ret_ty)
                }
                None => (CExpr::CallBuiltin(b, ces, span), ret_ty),
            },
            None => match (&sig.owner, sig.is_abstract) {
                // A method of an interface: which function runs depends on the receiver's class.
                (Owner::Iface(iid), true) => {
                    let mi = self.meta.ifaces[*iid as usize].methods.iter().position(|m| m.func == fid).unwrap_or(0) as u32;
                    (CExpr::CallMethod(*iid, mi, ces, writebacks, span), ret_ty)
                }
                _ => (CExpr::Call(fid, ces, writebacks, span), ret_ty),
            },
        }
    }

    fn construct(&mut self, cid: u32, args: &[ast::Arg], span: Span, expect: Option<&Type>) -> (CExpr, Type) {
        let info = self.meta.classes[cid as usize].clone();
        // A generic class is instantiated here: `Stack([1, 2])` is a `Stack[int]`.
        let targs = self.ctor_type_args(false, cid, expect);
        let names: Vec<(String, bool)> = info.fields.iter().map(|f| (f.name.clone(), f.default.is_some())).collect();
        let assignment = self.match_names(&names, args, span, &format!("`{}`", info.name));
        let mut ces = Vec::new();
        for (fi, slot) in assignment.iter().enumerate() {
            let fty = info.fields[fi].ty.subst(&targs);
            match slot {
                Some(ai) => {
                    let a = &args[*ai].value;
                    let (ce, got) = self.expr(a, Some(&fty));
                    ces.push(self.coerce(ce, &got, &fty, a.span, &format!("field `{}`", info.fields[fi].name)));
                }
                None => ces.push(info.fields[fi].default.clone().unwrap_or_else(none)),
            }
        }
        (CExpr::New(cid, ces), Type::Class(cid, std::sync::Arc::new(targs)))
    }

    fn construct_variant(&mut self, eid: u32, vi: u32, args: &[ast::Arg], span: Span, expect: Option<&Type>) -> (CExpr, Type) {
        let v = self.meta.enums[eid as usize].variants[vi as usize].clone();
        let targs = self.ctor_type_args(true, eid, expect);
        let names: Vec<(String, bool)> = v.fields.iter().map(|(n, _)| (n.clone(), false)).collect();
        let assignment = self.match_names(&names, args, span, &format!("variant `{}`", v.name));
        let mut ces = Vec::new();
        for (fi, slot) in assignment.iter().enumerate() {
            let fty = v.fields[fi].1.subst(&targs);
            match slot {
                Some(ai) => {
                    let a = &args[*ai].value;
                    let (ce, got) = self.expr(a, Some(&fty));
                    ces.push(self.coerce(ce, &got, &fty, a.span, &format!("field `{}`", v.fields[fi].0)));
                }
                None => ces.push(none()),
            }
        }
        (CExpr::Variant(eid, vi, ces), Type::Enum(eid, std::sync::Arc::new(targs)))
    }

    fn call_goal(&mut self, gid: u32, args: &[ast::Arg], span: Span) -> (CExpr, Type) {
        let goal = self.goals[gid as usize].clone();
        let names: Vec<(String, bool)> = goal.params.iter().map(|p| (p.name.clone(), false)).collect();
        let assignment = self.match_names(&names, args, span, &format!("goal `{}`", goal.name));
        let mut ces = Vec::new();
        for (pi, slot) in assignment.iter().enumerate() {
            let pty = goal.params[pi].ty.clone();
            match slot {
                Some(ai) => {
                    let a = &args[*ai].value;
                    let (ce, got) = self.expr(a, Some(&pty));
                    ces.push(self.coerce(ce, &got, &pty, a.span, &format!("argument `{}`", goal.params[pi].name)));
                }
                None => ces.push(none()),
            }
        }
        match goal.mode {
            GoalMode::Code => {
                self.add_effect(goal.allowed_effects);
                if let Some(f) = goal.impl_fn {
                    self.add_callee(f);
                }
                (CExpr::CallGoal(gid, ces, span), goal.ret.clone())
            }
            _ => {
                self.add_effect(FX_LLM | goal.allowed_effects);
                (CExpr::CallGoal(gid, ces, span), Type::result(goal.ret.clone()))
            }
        }
    }

    fn call_namespace(&mut self, ns: &str, member: &ast::Ident, args: &[ast::Arg], span: Span) -> (CExpr, Type) {
        if ns == "json" && member.name == "parse" {
            // json.parse(text, T) -> Result[T]
            if args.len() != 2 {
                self.diags.push(Diag::error("E0303", span, "`json.parse` takes the text and the target type").help("example: `cfg = json.parse(text, Config)?`"));
                self.check_args_loosely(args);
                return (none(), Type::Unknown);
            }
            let (tc, tty) = self.expr(&args[0].value, Some(&Type::Str));
            let tc = self.coerce(tc, &tty, &Type::Str, args[0].value.span, "JSON text");
            let target = self.type_from_expr(&args[1].value);
            if self.resolve(&target).has_iface() {
                let shown = self.show(&target);
                self.diags.push(
                    Diag::error("E0351", args[1].value.span, format!("cannot decode JSON into the interface type `{}`", shown))
                        .help("the data does not say which class to build: decode into a class, or into an `enum` whose variants name the alternatives"),
                );
                return (none(), Type::Unknown);
            }
            return (CExpr::Decode(boxed(tc), target.clone(), span), Type::result(target));
        }
        let found = self.namespaces.get(ns).and_then(|m| m.get(&member.name)).copied();
        match found {
            Some(fid) => self.call_fn(fid, None, args, span),
            None => {
                let names: Vec<String> = self.namespaces.get(ns).map(|m| m.keys().cloned().collect()).unwrap_or_default();
                let mut d = Diag::error("E0205", member.span, format!("`{}` has no function `{}`", ns, member.name));
                let special = match (ns, member.name.as_str()) {
                    ("json", "load") | ("json", "dump") => Some("read/write the file with `fs.read`/`fs.write` and convert with `json.loads`/`json.dumps`"),
                    ("time", "perf_counter") | ("time", "process_time") => Some("use `time.monotonic()`"),
                    ("rand", "sample") | ("rand", "choices") => Some("use `rand.shuffle(mut xs)` then slice, or `rand.choice(xs)` in a loop"),
                    ("math", "factorial") | ("math", "comb") | ("math", "prod") => Some("write the loop yourself; Iris `int` is 64-bit and traps on overflow"),
                    ("fs", "open") => Some("use `fs.read(path)?` / `fs.write(path, text)?`"),
                    ("env", "argv") => Some("use `env.args()`"),
                    _ => None,
                };
                if let Some(h) = special {
                    d = d.help(h);
                } else if let Some(s) = closest(&member.name, names.iter().map(|s| s.as_str())) {
                    d = d.fix(format!("did you mean `{}`?", s), member.span, s, false);
                } else {
                    let mut sorted = names.clone();
                    sorted.sort();
                    d = d.help(format!("`{}` provides: {}", ns, sorted.join(", ")));
                }
                self.diags.push(d);
                self.check_args_loosely(args);
                (none(), Type::Unknown)
            }
        }
    }

    /// Interpret an expression as a type (`int`, `list[Point]`, `dict[str, int]`).
    fn type_from_expr(&mut self, e: &ast::Expr) -> Type {
        fn conv(e: &ast::Expr) -> Option<ast::TypeExpr> {
            let kind = match &e.kind {
                ExprKind::Name(n) => ast::TypeKind::Name(n.clone(), Vec::new()),
                ExprKind::None => ast::TypeKind::None,
                ExprKind::Attr(o, f) => match &o.kind {
                    ExprKind::Name(m) => ast::TypeKind::Name(format!("{}.{}", m, f.name), Vec::new()),
                    _ => return None,
                },
                ExprKind::Index(base, arg) => {
                    let name = match &base.kind {
                        ExprKind::Name(n) => n.clone(),
                        ExprKind::Attr(o, f) => match &o.kind {
                            ExprKind::Name(m) => format!("{}.{}", m, f.name),
                            _ => return None,
                        },
                        _ => return None,
                    };
                    let args = match &arg.kind {
                        ExprKind::Tuple(items) => items.iter().map(conv).collect::<Option<Vec<_>>>()?,
                        _ => vec![conv(arg)?],
                    };
                    ast::TypeKind::Name(name, args)
                }
                ExprKind::Try(inner) => ast::TypeKind::Optional(Box::new(conv(inner)?)),
                _ => return None,
            };
            Some(ast::TypeExpr { kind, span: e.span })
        }
        match conv(e) {
            Some(t) => self.resolve_type(&t),
            None => {
                self.diags.push(Diag::error("E0203", e.span, "expected a type here").help("for example `int`, `list[str]`, `dict[str, float]` or a class name"));
                Type::Unknown
            }
        }
    }

    fn type_key(&self, t: &Type) -> Option<&'static str> {
        Some(match t {
            Type::Str => "str",
            Type::List(_) => "list",
            Type::Dict(..) => "dict",
            Type::Set(_) => "set",
            Type::Option(_) => "Option",
            Type::Result(_) => "Result",
            Type::Json => "Json",
            Type::Int => "int",
            Type::Float => "float",
            _ => return None,
        })
    }

    fn method_call(&mut self, recv_ast: &ast::Expr, rc: CExpr, rty: Type, member: &ast::Ident, args: &[ast::Arg], span: Span) -> (CExpr, Type) {
        let rty = self.prune(&rty);
        let name = member.name.as_str();
        match &rty {
            Type::Unknown => {
                self.check_args_loosely(args);
                return (none(), Type::Unknown);
            }
            Type::Var(_) => {
                // Infer the receiver from the method where that is unambiguous (`xs = []; xs.append(1)`).
                let guess = match name {
                    "append" | "extend" | "insert" | "sort" | "reverse" => Some(Type::list(self.fresh())),
                    "add" | "discard" => Some(Type::set(self.fresh())),
                    "items" | "keys" | "values" | "setdefault" | "update" => {
                        let k = self.fresh();
                        Some(Type::dict(k, self.fresh()))
                    }
                    _ => None,
                };
                if let Some(g) = guess {
                    self.unify(&rty, &g);
                    return self.method_call(recv_ast, rc, g, member, args, span);
                }
                self.diags.push(Diag::error("E0311", recv_ast.span, "cannot infer the type of this value before a method is called on it").help("annotate the variable where it is created, e.g. `xs: list[int] = []`"));
                self.check_args_loosely(args);
                return (none(), Type::Unknown);
            }
            Type::Class(cid, targs) => {
                let info = self.meta.classes[*cid as usize].clone();
                if let Some(&fid) = info.methods.get(name) {
                    return self.call_fn(fid, Some((recv_ast, rc, rty.clone())), args, span);
                }
                if let Some(fi) = info.field_index(name) {
                    let fty = info.fields[fi].ty.subst(targs);
                    return self.call_value(CExpr::Field(boxed(rc), fi as u32), fty, args, span);
                }
                if matches!(name, "copy" | "clone" | "deepcopy") && args.is_empty() {
                    return (rc, rty.clone()); // values are already independent copies
                }
                if let Some(r) = self.redundant_unwrap(recv_ast, &rc, &rty, member, args, span) {
                    return r;
                }
                let mut names: Vec<String> = info.methods.keys().cloned().collect();
                names.extend(info.fields.iter().map(|f| f.name.clone()));
                let mut d = Diag::error("E0205", member.span, format!("`{}` has no method `{}`", info.name, name));
                if let Some(s) = closest(name, names.iter().map(|s| s.as_str())) {
                    d = d.fix(format!("did you mean `{}`?", s), member.span, s, false);
                } else {
                    names.sort();
                    d = d.help(format!("`{}` has: {}", info.name, names.join(", ")));
                }
                self.diags.push(d);
                self.check_args_loosely(args);
                return (none(), Type::Unknown);
            }
            Type::Iface(iid) => {
                let info = self.meta.ifaces[*iid as usize].clone();
                if let Some(mi) = info.method_index(name) {
                    return self.call_fn(info.methods[mi].func, Some((recv_ast, rc, rty.clone())), args, span);
                }
                if matches!(name, "copy" | "clone" | "deepcopy") && args.is_empty() {
                    return (rc, rty.clone()); // values are already independent copies
                }
                if let Some(r) = self.redundant_unwrap(recv_ast, &rc, &rty, member, args, span) {
                    return r;
                }
                let names: Vec<String> = info.methods.iter().map(|m| m.name.clone()).collect();
                let mut d = Diag::error("E0205", member.span, format!("interface `{}` has no method `{}`", info.name, name));
                if let Some(s) = closest(name, names.iter().map(|s| s.as_str())) {
                    d = d.fix(format!("did you mean `{}`?", s), member.span, s, false);
                } else {
                    d = d.help(format!(
                        "only what `{}` declares can be called on it ({}); add `def {}(self, ...)` to the interface to require it of every class",
                        info.name,
                        if names.is_empty() { "nothing yet".to_string() } else { names.join(", ") },
                        name
                    ));
                }
                self.diags.push(d);
                self.check_args_loosely(args);
                return (none(), Type::Unknown);
            }
            Type::Enum(eid, _) => {
                let info = self.meta.enums[*eid as usize].clone();
                if let Some(&fid) = info.methods.get(name) {
                    return self.call_fn(fid, Some((recv_ast, rc, rty.clone())), args, span);
                }
                if let Some(r) = self.redundant_unwrap(recv_ast, &rc, &rty, member, args, span) {
                    return r;
                }
                self.diags.push(Diag::error("E0205", member.span, format!("enum `{}` has no method `{}`", info.name, name)).help("define it inside the enum with `def name(self, ...)`, or `match` on the value"));
                self.check_args_loosely(args);
                return (none(), Type::Unknown);
            }
            _ => {}
        }
        // Arity-dependent builtin methods.
        match (&rty, name) {
            (Type::Dict(k, v), "get") => {
                let (k, v) = ((**k).clone(), (**v).clone());
                if args.is_empty() || args.len() > 2 {
                    self.err("E0303", span, "`dict.get` takes a key and an optional default");
                    self.check_args_loosely(args);
                    return (none(), Type::option(v));
                }
                let (kc, kt) = self.expr(&args[0].value, Some(&k));
                let kc = self.coerce(kc, &kt, &k, args[0].value.span, "key");
                if args.len() == 2 && !matches!(args[1].value.kind, ExprKind::None) {
                    let (dc, dt) = self.expr(&args[1].value, Some(&v));
                    let dc = self.coerce(dc, &dt, &v, args[1].value.span, "default value");
                    return (CExpr::CallBuiltin(B::DictGetOr, vec![rc, kc, dc], span), v);
                }
                return (CExpr::CallBuiltin(B::DictGet, vec![rc, kc], span), Type::option(v));
            }
            (Type::Dict(k, v), "pop") => {
                let (k, v) = ((**k).clone(), (**v).clone());
                if args.is_empty() || args.len() > 2 {
                    self.err("E0303", span, "`dict.pop` takes a key and an optional default");
                    self.check_args_loosely(args);
                    return (none(), v);
                }
                let Some((place, _)) = self.place(recv_ast) else {
                    self.check_args_loosely(args);
                    return (none(), v);
                };
                let (kc, kt) = self.expr(&args[0].value, Some(&k));
                let kc = self.coerce(kc, &kt, &k, args[0].value.span, "key");
                if args.len() == 2 {
                    if matches!(args[1].value.kind, ExprKind::None) {
                        return (CExpr::CallBuiltinMut(B::DictPopOr, place, vec![kc, none()], span), Type::option(v));
                    }
                    let (dc, dt) = self.expr(&args[1].value, Some(&v));
                    let dc = self.coerce(dc, &dt, &v, args[1].value.span, "default value");
                    return (CExpr::CallBuiltinMut(B::DictPopOr, place, vec![kc, dc], span), v);
                }
                return (CExpr::CallBuiltinMut(B::DictPop, place, vec![kc], span), v);
            }
            (Type::List(elem), "sort") => {
                let elem = (**elem).clone();
                let Some((place, _)) = self.place(recv_ast) else {
                    self.check_args_loosely(args);
                    return (none(), Type::NoneT);
                };
                let (key, reverse) = self.key_reverse_args(args, &elem, span, "list.sort");
                return match key {
                    Some(kf) => {
                        let keys = self.keys_comp(Self::place_read(&place), kf);
                        (CExpr::CallBuiltinMut(B::ListSortKey, place, vec![keys, reverse], span), Type::NoneT)
                    }
                    None => (CExpr::CallBuiltinMut(B::ListSort, place, vec![reverse], span), Type::NoneT),
                };
            }
            (Type::Str, "format") => {
                self.diags.push(Diag::error("E0735", member.span, "`str.format` is not supported").help("use an f-string: f\"{name}: {value:.2f}\""));
                self.check_args_loosely(args);
                return (none(), Type::Str);
            }
            (Type::Str, "encode") | (Type::Str, "decode") => {
                self.diags.push(Diag::error("E0735", member.span, "Iris strings are always text (UTF-8); there is no separate bytes type").fix("remove the call", Span::new(span.file, recv_ast.span.hi, span.hi), "", false));
                self.check_args_loosely(args);
                return (rc, Type::Str);
            }
            (Type::Task(_), "result") | (Type::Task(_), "join") | (Type::Task(_), "wait") => {
                self.diags.push(Diag::error("E0205", member.span, "get a task's result with `await task`"));
                return (none(), Type::Unknown);
            }
            _ => {}
        }
        if let Some(key) = self.type_key(&rty) {
            if let Some(&fid) = self.builtin_methods.get(&(key.to_string(), name.to_string())) {
                return self.call_fn(fid, Some((recv_ast, rc, rty.clone())), args, span);
            }
        }
        if !matches!(rty, Type::Option(_) | Type::Result(_)) {
            if let Some(r) = self.redundant_unwrap(recv_ast, &rc, &rty, member, args, span) {
                return r;
            }
        }
        // Not found: explain.
        let shown = self.show(&rty);
        let mut d = Diag::error("E0205", member.span, format!("`{}` has no method `{}`", shown, name));
        let inner_has = |ck: &Checker, inner: &Type| -> bool {
            match ck.prune(inner) {
                Type::Class(cid, _) => ck.meta.classes[cid as usize].methods.contains_key(name) || ck.meta.classes[cid as usize].field_index(name).is_some(),
                Type::Enum(eid, _) => ck.meta.enums[eid as usize].methods.contains_key(name),
                Type::Iface(iid) => ck.meta.ifaces[iid as usize].method_index(name).is_some(),
                other => ck.type_key(&other).map(|k| ck.builtin_methods.contains_key(&(k.to_string(), name.to_string())) || matches!(name, "get" | "pop" | "sort")).unwrap_or(false),
            }
        };
        match &rty {
            Type::Option(inner) if inner_has(self, inner) => {
                d = Diag::error("E0314", recv_ast.span, format!("this value may be `None`; cannot call `.{}()` on a `{}`", name, shown))
                    .help("store it in a variable and test it first (`if x is not None:`), or use `.unwrap_or(default)`");
            }
            Type::Result(inner) if inner_has(self, inner) => {
                d = Diag::error("E0314", recv_ast.span, format!("this is a `Result`; unwrap it before calling `.{}()`", name))
                    .help("`?` propagates the error; or `match` on `Ok(v)` / `Err(e)`")
                    .fix("add `?`", recv_ast.span.end(), "?", self.in_result_fn());
            }
            _ => {
                let key = self.type_key(&rty).unwrap_or("");
                let names: Vec<String> = self.builtin_methods.keys().filter(|(k, _)| k == key).map(|(_, m)| m.clone()).collect();
                d = match name {
                    "len" | "length" | "size" => d.help("use `len(x)`"),
                    "contains" | "includes" | "has" | "has_key" | "__contains__" => d.help("use the `in` operator: `item in collection`"),
                    "push" | "push_back" | "add" if key == "list" => d.fix("use `append`", member.span, "append", true),
                    "append" | "push" if key == "set" => d.fix("use `add`", member.span, "add", true),
                    "to_string" | "toString" | "to_str" => d.help("use `str(x)`"),
                    "map" | "filter" | "forEach" | "for_each" | "reduce" => d.help("use a comprehension (`[f(x) for x in xs if cond]`) or a `for` loop"),
                    "iter" | "into_iter" | "collect" | "to_list" | "tolist" => d.help("collections are iterated directly; no conversion call is needed"),
                    "items" | "keys" | "values" if key == "Json" => d.help("convert first: `j.as_dict()` returns `dict[str, Json]?`"),
                    // An optional asked a `Result`'s question, or the other way round
                    // (values that are neither were handled by `redundant_unwrap`).
                    "is_ok" | "is_err" | "is_some" | "is_none" => match (&rty, name) {
                        (Type::Option(_), "is_ok") => d.help("this value is optional, not a `Result`: ask `is_some()`, or test `x is not None`").fix("use `is_some`", member.span, "is_some", true),
                        (Type::Option(_), "is_err") => d.help("this value is optional, not a `Result`: ask `is_none()`, or test `x is None`").fix("use `is_none`", member.span, "is_none", true),
                        (Type::Result(_), "is_some") => d.help("this value is a `Result`, not an optional: ask `is_ok()`").fix("use `is_ok`", member.span, "is_ok", true),
                        (Type::Result(_), "is_none") => d.help("this value is a `Result`, not an optional: ask `is_err()`").fix("use `is_err`", member.span, "is_err", true),
                        _ => d,
                    },
                    "lower_case" | "toLowerCase" | "to_lowercase" => d.fix("use `lower`", member.span, "lower", true),
                    "upper_case" | "toUpperCase" | "to_uppercase" => d.fix("use `upper`", member.span, "upper", true),
                    "trim" => d.fix("use `strip`", member.span, "strip", true),
                    "starts_with" | "startsWith" => d.fix("use `startswith`", member.span, "startswith", true),
                    "ends_with" | "endsWith" => d.fix("use `endswith`", member.span, "endswith", true),
                    "indexOf" | "index_of" => d.fix("use `find`", member.span, "find", true),
                    _ => match closest(name, names.iter().map(|s| s.as_str())) {
                        Some(s) => d.fix(format!("did you mean `{}`?", s), member.span, s, false),
                        None => {
                            let mut sorted = names.clone();
                            sorted.sort();
                            if sorted.is_empty() {
                                d
                            } else {
                                d.help(format!("`{}` methods: {}", key, sorted.join(", ")))
                            }
                        }
                    },
                };
            }
        }
        self.diags.push(d);
        self.check_args_loosely(args);
        (none(), Type::Unknown)
    }

    /// `.unwrap()`, `.unwrap_or(d)`, `.is_some()`, `.is_none()`, `.is_ok()`, `.is_err()` on a value
    /// that is neither optional nor a `Result` — typically a variable that was already tested for
    /// `None`. The call has nothing to do: the fix drops it, or replaces a test by its answer.
    /// The fix is automatic unless dropping the call would also drop a call inside it.
    fn redundant_unwrap(&mut self, recv_ast: &ast::Expr, rc: &CExpr, rty: &Type, member: &ast::Ident, args: &[ast::Arg], span: Span) -> Option<(CExpr, Type)> {
        let name = member.name.as_str();
        let answer = match name {
            "unwrap" | "unwrap_or" => None,
            "is_some" | "is_ok" => Some(true),
            "is_none" | "is_err" => Some(false),
            _ => return None,
        };
        let shown = self.show(rty);
        // The usual way to get here: a variable declared `T?` that an earlier test narrowed to `T`.
        let narrowed = match &recv_ast.kind {
            ExprKind::Name(n) => match self.f.vars.get(n) {
                Some(v) => matches!(self.prune(&v.ty), Type::Option(_)) && self.f.narrowed.get(v.idx).map(|x| x.is_some()).unwrap_or(false),
                None => false,
            },
            _ => false,
        };
        let mut d = if narrowed {
            let var = self.sources.snippet(recv_ast.span).to_string();
            Diag::error("E0205", member.span, format!("`{}` is of type `{}` here (it was already tested for `None`), so `.{}()` has nothing to do", var, shown, name))
        } else {
            Diag::error("E0205", member.span, format!("`{}` has no method `{}`", shown, name)).help(format!("`{}` is not a `Result` or optional, so there is nothing to unwrap", shown))
        };
        let inert = |e: &ast::Expr| -> bool {
            let mut calls = false;
            walk_expr(e, &mut |x| {
                if matches!(x.kind, ExprKind::Call { .. } | ExprKind::Await(_) | ExprKind::Spawn(_) | ExprKind::Try(_)) {
                    calls = true;
                }
            });
            !calls
        };
        d = match answer {
            None => d.fix("use the value directly", Span::new(span.file, recv_ast.span.hi, span.hi), "", args.iter().all(|a| inert(&a.value))),
            Some(yes) => {
                let text = if yes { "True" } else { "False" };
                d.fix(format!("the answer is always `{}`", text), span, text, inert(recv_ast))
            }
        };
        self.diags.push(d);
        self.check_args_loosely(args);
        Some(match answer {
            None => (rc.clone(), rty.clone()),
            Some(yes) => (CExpr::Const(Value::Bool(yes)), Type::Bool),
        })
    }

    /// Parse `key=` / `reverse=` arguments shared by `sorted`, `list.sort`, `min`, `max`.
    fn key_reverse_args(&mut self, args: &[ast::Arg], elem: &Type, span: Span, what: &str) -> (Option<CExpr>, CExpr) {
        let mut key = None;
        let mut reverse = CExpr::Const(Value::Bool(false));
        for a in args {
            match a.name.as_ref().map(|n| n.name.as_str()) {
                Some("key") => {
                    if matches!(a.value.kind, ExprKind::None) {
                        continue;
                    }
                    let k = self.fresh();
                    let want = Type::func(vec![elem.clone()], k);
                    let (kc, kt) = self.expr(&a.value, Some(&want));
                    key = Some(self.coerce(kc, &kt, &want, a.value.span, "`key` function"));
                }
                Some("reverse") => {
                    let (rc, rt) = self.expr(&a.value, Some(&Type::Bool));
                    reverse = self.coerce(rc, &rt, &Type::Bool, a.value.span, "`reverse`");
                }
                Some(other) => {
                    self.err("E0305", span, format!("`{}` has no parameter named `{}` (only `key` and `reverse`)", what, other));
                    let _ = self.expr(&a.value, None);
                }
                None => {
                    self.diags.push(Diag::error("E0304", a.value.span, format!("`{}` takes `key=` and `reverse=` as keyword arguments", what)));
                    let _ = self.expr(&a.value, None);
                }
            }
        }
        (key, reverse)
    }

    /// `[key(x) for x in xs]` where `key` is a function value expression.
    fn keys_comp(&mut self, xs: CExpr, key: CExpr) -> CExpr {
        let kslot = self.f.alloc_slot();
        let xslot = self.f.alloc_slot();
        // The key closure is evaluated once (Tee) by the first condition-free step: wrap as a tuple-less sequence.
        let call = CExpr::CallValue(boxed(CExpr::Local(kslot)), vec![CExpr::Local(xslot)], Span::default());
        let comp = CExpr::Comp(Box::new(Comp { kind: CompKind::List, elt: call, val: None, clauses: vec![CClause { pat: CPat::Bind(Root::Local(xslot)), iter: xs, conds: Vec::new() }] }));
        // Evaluate `key` into its slot first, then build the keys list: `(tee(k, key), comp)[1]`.
        CExpr::Index(boxed(CExpr::Tuple(vec![CExpr::Tee(kslot, boxed(key)), comp])), boxed(CExpr::Const(Value::Int(1))), Span::default())
    }

    // ---------------------------------------------------- special calls

    fn positional<'x>(&mut self, name: &str, args: &'x [ast::Arg], min: usize, max: usize, span: Span) -> Option<Vec<&'x ast::Expr>> {
        if let Some(a) = args.iter().find(|a| a.name.is_some()) {
            let key = a.name.as_ref().unwrap();
            self.err("E0305", key.span, format!("`{}` does not take keyword argument `{}`", name, key.name));
            self.check_args_loosely(args);
            return None;
        }
        if args.len() < min || args.len() > max {
            let want = if min == max { format!("{}", min) } else { format!("{} to {}", min, max) };
            self.err("E0303", span, format!("`{}` takes {} argument(s), got {}", name, want, args.len()));
            self.check_args_loosely(args);
            return None;
        }
        Some(args.iter().map(|a| &a.value).collect())
    }

    fn special_call(&mut self, name: &str, name_span: Span, args: &[ast::Arg], span: Span, expect: Option<&Type>) -> (CExpr, Type) {
        match name {
            "print" | "eprint" => {
                let mut sep = CExpr::Const(Value::str(" "));
                let mut end = CExpr::Const(Value::str("\n"));
                let mut vals = Vec::new();
                let mut to_stderr = name == "eprint";
                for a in args {
                    match a.name.as_ref().map(|n| n.name.as_str()) {
                        None => {
                            let (ce, _) = self.expr(&a.value, None);
                            vals.push(ce);
                        }
                        Some("sep") => {
                            let (ce, ty) = self.expr(&a.value, Some(&Type::Str));
                            sep = self.coerce(ce, &ty, &Type::Str, a.value.span, "`sep`");
                        }
                        Some("end") => {
                            let (ce, ty) = self.expr(&a.value, Some(&Type::Str));
                            end = self.coerce(ce, &ty, &Type::Str, a.value.span, "`end`");
                        }
                        Some("flush") => {
                            let _ = self.expr(&a.value, None);
                        }
                        Some("file") => {
                            // print(..., file=sys.stderr)
                            to_stderr = true;
                        }
                        Some(other) => self.err("E0305", a.value.span, format!("`print` has no parameter `{}`", other)),
                    }
                }
                let mut all = vec![sep, end];
                all.extend(vals);
                (CExpr::CallBuiltin(if to_stderr { B::EPrint } else { B::Print }, all, span), Type::NoneT)
            }
            "len" => {
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Int) };
                let (ce, ty) = self.expr(a[0], None);
                match self.prune(&ty) {
                    Type::Str | Type::List(_) | Type::Dict(..) | Type::Set(_) | Type::Tuple(_) | Type::Json | Type::Unknown => {}
                    Type::Option(_) => self.diags.push(Diag::error("E0314", a[0].span, "this value may be `None`; cannot take its length").help("test it first or use `.unwrap_or(default)`")),
                    Type::Result(_) => self.diags.push(Diag::error("E0314", a[0].span, "this is a `Result`; unwrap it first").fix("add `?`", a[0].span.end(), "?", self.in_result_fn())),
                    other => {
                        let shown = self.show(&other);
                        self.err("E0301", a[0].span, format!("`len` needs a str, list, dict, set or tuple, found `{}`", shown));
                    }
                }
                (CExpr::CallBuiltin(B::Len, vec![ce], span), Type::Int)
            }
            "str" | "repr" => {
                if args.is_empty() && name == "str" {
                    return (CExpr::Const(Value::str("")), Type::Str);
                }
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Str) };
                let (ce, _) = self.expr(a[0], None);
                (CExpr::CallBuiltin(if name == "str" { B::ToStr } else { B::Repr }, vec![ce], span), Type::Str)
            }
            "int" => {
                let Some(a) = self.positional(name, args, 1, 2, span) else { return (none(), Type::Int) };
                let (ce, ty) = self.expr(a[0], None);
                match self.prune(&ty) {
                    Type::Int => (ce, Type::Int),
                    Type::Float => (CExpr::CallBuiltin(B::FloatToInt, vec![ce], span), Type::Int),
                    Type::Bool => (CExpr::CallBuiltin(B::BoolToInt, vec![ce], span), Type::Int),
                    Type::Str => {
                        let base = if a.len() == 2 {
                            let (bc, bt) = self.expr(a[1], Some(&Type::Int));
                            self.coerce(bc, &bt, &Type::Int, a[1].span, "base")
                        } else {
                            CExpr::Const(Value::Int(10))
                        };
                        (CExpr::CallBuiltin(B::ParseInt, vec![ce, base], span), Type::result(Type::Int))
                    }
                    Type::Unknown => (none(), Type::Unknown),
                    other => {
                        let shown = self.show(&other);
                        let mut d = Diag::error("E0301", a[0].span, format!("`int()` converts a str, float or bool, found `{}`", shown));
                        if matches!(other, Type::Result(_)) {
                            d = d.help("unwrap the `Result` first").fix("add `?`", a[0].span.end(), "?", self.in_result_fn());
                        } else if matches!(other, Type::Option(_)) {
                            d = d.help("the value may be `None`; test it first or use `.unwrap_or(default)`");
                        }
                        self.diags.push(d);
                        (none(), Type::Unknown)
                    }
                }
            }
            "float" => {
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Float) };
                let (ce, ty) = self.expr(a[0], None);
                match self.prune(&ty) {
                    Type::Float => (ce, Type::Float),
                    Type::Int => (
                        match ce {
                            CExpr::Const(Value::Int(i)) => CExpr::Const(Value::Float(i as f64)),
                            other => CExpr::ToFloat(boxed(other)),
                        },
                        Type::Float,
                    ),
                    Type::Str => (CExpr::CallBuiltin(B::ParseFloat, vec![ce], span), Type::result(Type::Float)),
                    Type::Unknown => (none(), Type::Unknown),
                    other => {
                        let shown = self.show(&other);
                        self.err("E0301", a[0].span, format!("`float()` converts a str or int, found `{}`", shown));
                        (none(), Type::Unknown)
                    }
                }
            }
            "bool" => {
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Bool) };
                let (ce, ty) = self.expr(a[0], None);
                match self.prune(&ty) {
                    Type::Int | Type::Float => (CExpr::Truthy(boxed(ce)), Type::Bool),
                    _ => (self.truthy_of(ce, &ty, a[0].span), Type::Bool),
                }
            }
            "abs" => {
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Int) };
                let (ce, ty) = self.expr(a[0], None);
                let ty = self.prune(&ty);
                if !matches!(ty, Type::Int | Type::Float | Type::Unknown) {
                    let shown = self.show(&ty);
                    self.err("E0301", a[0].span, format!("`abs` needs a number, found `{}`", shown));
                }
                (CExpr::CallBuiltin(B::Abs, vec![ce], span), ty)
            }
            "round" => {
                let Some(a) = self.positional(name, args, 1, 2, span) else { return (none(), Type::Int) };
                let (ce, ty) = self.expr(a[0], Some(&Type::Float));
                let ce = self.coerce(ce, &ty, &Type::Float, a[0].span, "`round` argument");
                if a.len() == 2 {
                    let (nc, nt) = self.expr(a[1], Some(&Type::Int));
                    let nc = self.coerce(nc, &nt, &Type::Int, a[1].span, "`ndigits`");
                    (CExpr::CallBuiltin(B::RoundN, vec![ce, nc], span), Type::Float)
                } else {
                    (CExpr::CallBuiltin(B::Round, vec![ce], span), Type::Int)
                }
            }
            "min" | "max" => {
                let is_min = name == "min";
                let pos: Vec<&ast::Arg> = args.iter().filter(|a| a.name.is_none()).collect();
                let kw: Vec<ast::Arg> = args.iter().filter(|a| a.name.is_some()).cloned().collect();
                if pos.is_empty() {
                    self.err("E0303", span, format!("`{}` needs at least one argument", name));
                    return (none(), Type::Unknown);
                }
                let (xs, elem) = if pos.len() == 1 {
                    let (ce, ty) = self.expr(&pos[0].value, None);
                    let elem = match self.prune(&ty) {
                        Type::List(x) | Type::Set(x) => (*x).clone(),
                        Type::Dict(k, _) => (*k).clone(),
                        Type::Str => Type::Str,
                        Type::Unknown => Type::Unknown,
                        other => {
                            let shown = self.show(&other);
                            self.diags.push(Diag::error("E0301", pos[0].value.span, format!("`{}` of a single `{}`: pass a list, or two or more values", name, shown)));
                            Type::Unknown
                        }
                    };
                    (ce, elem)
                } else {
                    let items: Vec<ast::Expr> = pos.iter().map(|a| a.value.clone()).collect();
                    let (ces, ty) = self.elements(&items, None, name);
                    (CExpr::List(ces), ty)
                };
                let (key, _) = self.key_reverse_args(&kw, &elem, span, name);
                match key {
                    Some(kf) => {
                        let tmp = self.f.alloc_slot();
                        let keys = self.keys_comp(CExpr::Local(tmp), kf);
                        (CExpr::CallBuiltin(if is_min { B::MinKey } else { B::MaxKey }, vec![CExpr::Tee(tmp, boxed(xs)), keys], span), elem)
                    }
                    None => (CExpr::CallBuiltin(if is_min { B::MinOf } else { B::MaxOf }, vec![xs], span), elem),
                }
            }
            "sum" => {
                let Some(a) = self.positional(name, args, 1, 2, span) else { return (none(), Type::Int) };
                let (ce, ty) = self.expr(a[0], None);
                let elem = match self.prune(&ty) {
                    Type::List(x) | Type::Set(x) => self.prune(&x),
                    Type::Unknown => Type::Unknown,
                    other => {
                        let shown = self.show(&other);
                        self.err("E0301", a[0].span, format!("`sum` needs a list of numbers, found `{}`", shown));
                        Type::Unknown
                    }
                };
                let elem = match elem {
                    Type::Var(_) => {
                        self.unify(&elem, &Type::Int);
                        Type::Int
                    }
                    Type::Int | Type::Float | Type::Unknown => elem,
                    other => {
                        let shown = self.show(&other);
                        self.diags.push(Diag::error("E0301", a[0].span, format!("`sum` needs numbers, found elements of type `{}`", shown)).help("for strings use `\"\".join(parts)`; for booleans count with `sum(1 for x in xs if cond)`"));
                        Type::Unknown
                    }
                };
                let mut call = CExpr::CallBuiltin(B::Sum, vec![ce], span);
                if elem == Type::Float {
                    // `sum([])` of floats must still be a float.
                    call = CExpr::ToFloat(boxed(call));
                }
                let mut out_ty = elem.clone();
                if a.len() == 2 {
                    let (sc, st) = self.expr(a[1], Some(&elem));
                    let (res, rty) = self.binary_typed(BinOp::Add, call, elem, sc, st, span, a[0].span, a[1].span);
                    call = res;
                    out_ty = rty;
                }
                (call, out_ty)
            }
            "range" => {
                let Some(a) = self.positional(name, args, 1, 3, span) else { return (none(), Type::list(Type::Int)) };
                let mut parts = Vec::new();
                for x in &a {
                    let (ce, ty) = self.expr(x, Some(&Type::Int));
                    parts.push(self.coerce(ce, &ty, &Type::Int, x.span, "range bound"));
                }
                let all = match parts.len() {
                    1 => vec![CExpr::Const(Value::Int(0)), parts.remove(0), CExpr::Const(Value::Int(1))],
                    2 => {
                        parts.push(CExpr::Const(Value::Int(1)));
                        parts
                    }
                    _ => parts,
                };
                (CExpr::CallBuiltin(B::RangeList, all, span), Type::list(Type::Int))
            }
            "sorted" => {
                let pos: Vec<&ast::Arg> = args.iter().filter(|a| a.name.is_none()).collect();
                let kw: Vec<ast::Arg> = args.iter().filter(|a| a.name.is_some()).cloned().collect();
                if pos.len() != 1 {
                    self.err("E0303", span, "`sorted` takes one collection plus optional `key=` and `reverse=`");
                    self.check_args_loosely(args);
                    return (none(), Type::Unknown);
                }
                let (ce, ty) = self.expr(&pos[0].value, None);
                let elem = self.iter_elem(&ty, pos[0].value.span);
                let (key, reverse) = self.key_reverse_args(&kw, &elem, span, "sorted");
                match key {
                    Some(kf) => {
                        let tmp = self.f.alloc_slot();
                        let keys = self.keys_comp(CExpr::Local(tmp), kf);
                        (CExpr::CallBuiltin(B::SortedKey, vec![CExpr::Tee(tmp, boxed(ce)), keys, reverse], span), Type::list(elem))
                    }
                    None => (CExpr::CallBuiltin(B::Sorted, vec![ce, reverse], span), Type::list(elem)),
                }
            }
            "reversed" => {
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Unknown) };
                let (ce, ty) = self.expr(a[0], None);
                let elem = self.iter_elem(&ty, a[0].span);
                (CExpr::CallBuiltin(B::Reversed, vec![ce], span), Type::list(elem))
            }
            "enumerate" => {
                let pos: Vec<&ast::Arg> = args.iter().filter(|a| a.name.is_none()).collect();
                let start_kw = args.iter().find(|a| a.name.as_ref().map(|n| n.name == "start").unwrap_or(false));
                if pos.is_empty() || pos.len() > 2 {
                    self.err("E0303", span, "`enumerate` takes a collection and an optional start");
                    self.check_args_loosely(args);
                    return (none(), Type::Unknown);
                }
                let (ce, ty) = self.expr(&pos[0].value, None);
                let elem = self.iter_elem(&ty, pos[0].value.span);
                let start_ast = pos.get(1).map(|a| &a.value).or(start_kw.map(|a| &a.value));
                let start = match start_ast {
                    Some(s) => {
                        let (sc, st) = self.expr(s, Some(&Type::Int));
                        self.coerce(sc, &st, &Type::Int, s.span, "`start`")
                    }
                    None => CExpr::Const(Value::Int(0)),
                };
                (CExpr::CallBuiltin(B::Enumerate, vec![ce, start], span), Type::list(Type::tuple(vec![Type::Int, elem])))
            }
            "zip" => {
                let Some(a) = self.positional(name, args, 2, 3, span) else { return (none(), Type::Unknown) };
                let mut ces = Vec::new();
                let mut elems = Vec::new();
                for x in &a {
                    let (ce, ty) = self.expr(x, None);
                    elems.push(self.iter_elem(&ty, x.span));
                    ces.push(ce);
                }
                let b = if ces.len() == 2 { B::Zip2 } else { B::Zip3 };
                (CExpr::CallBuiltin(b, ces, span), Type::list(Type::tuple(elems)))
            }
            "any" | "all" => {
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Bool) };
                let want = Type::list(Type::Bool);
                let (ce, ty) = self.expr(a[0], Some(&want));
                let ce = match self.try_coerce(ce, &ty, &want) {
                    Ok(c) => c,
                    Err(c) => {
                        let shown = self.show(&ty);
                        self.diags.push(
                            Diag::error("E0301", a[0].span, format!("`{}` needs a list of `bool`, found `{}`", name, shown))
                                .help(format!("write the test explicitly, e.g. `{}(x > 0 for x in xs)`", name)),
                        );
                        c
                    }
                };
                (CExpr::CallBuiltin(if name == "any" { B::Any } else { B::All }, vec![ce], span), Type::Bool)
            }
            "map" | "filter" => {
                let Some(a) = self.positional(name, args, 2, 2, span) else { return (none(), Type::Unknown) };
                let (xs, xty) = self.expr(a[1], None);
                let elem = self.iter_elem(&xty, a[1].span);
                let r = if name == "map" { self.fresh() } else { Type::Bool };
                let want = Type::func(vec![elem.clone()], r.clone());
                let (fc, fty) = self.expr(a[0], Some(&want));
                let fc = self.coerce(fc, &fty, &want, a[0].span, "function argument");
                let kslot = self.f.alloc_slot();
                let xslot = self.f.alloc_slot();
                let call = CExpr::CallValue(boxed(CExpr::Local(kslot)), vec![CExpr::Local(xslot)], span);
                let clause_iter = CExpr::Index(boxed(CExpr::Tuple(vec![CExpr::Tee(kslot, boxed(fc)), xs])), boxed(CExpr::Const(Value::Int(1))), span);
                if name == "map" {
                    let comp = Comp { kind: CompKind::List, elt: call, val: None, clauses: vec![CClause { pat: CPat::Bind(Root::Local(xslot)), iter: clause_iter, conds: Vec::new() }] };
                    (CExpr::Comp(Box::new(comp)), Type::list(r))
                } else {
                    let comp = Comp { kind: CompKind::List, elt: CExpr::Local(xslot), val: None, clauses: vec![CClause { pat: CPat::Bind(Root::Local(xslot)), iter: clause_iter, conds: vec![call] }] };
                    (CExpr::Comp(Box::new(comp)), Type::list(elem))
                }
            }
            "list" | "set" | "frozenset" => {
                let is_list = name == "list";
                if args.is_empty() {
                    let hint = expect.map(|t| self.strip_wrappers(t));
                    let elem = match (&hint, is_list) {
                        (Some(Type::List(x)), true) | (Some(Type::Set(x)), false) => (**x).clone(),
                        _ => self.fresh(),
                    };
                    return if is_list { (CExpr::List(Vec::new()), Type::list(elem)) } else { (CExpr::Set(Vec::new()), Type::set(elem)) };
                }
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Unknown) };
                let (ce, ty) = self.expr(a[0], None);
                let elem = self.iter_elem(&ty, a[0].span);
                if is_list {
                    (CExpr::CallBuiltin(B::ToList, vec![ce], span), Type::list(elem))
                } else {
                    (CExpr::CallBuiltin(B::ToSet, vec![ce], span), Type::set(elem))
                }
            }
            "dict" => {
                if args.is_empty() {
                    let hint = expect.map(|t| self.strip_wrappers(t));
                    let (k, v) = match &hint {
                        Some(Type::Dict(k, v)) => ((**k).clone(), (**v).clone()),
                        _ => (self.fresh(), self.fresh()),
                    };
                    return (CExpr::Dict(Vec::new()), Type::dict(k, v));
                }
                if args.iter().all(|a| a.name.is_some()) {
                    // dict(a=1, b=2)
                    let keys: Vec<CExpr> = args.iter().map(|a| CExpr::Const(Value::str(&a.name.as_ref().unwrap().name))).collect();
                    let vals: Vec<ast::Expr> = args.iter().map(|a| a.value.clone()).collect();
                    let (vces, vty) = self.elements(&vals, None, "dict value");
                    return (CExpr::Dict(keys.into_iter().zip(vces).collect()), Type::dict(Type::Str, vty));
                }
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Unknown) };
                let (ce, ty) = self.expr(a[0], None);
                match self.prune(&ty) {
                    Type::Dict(k, v) => (ce, Type::Dict(k, v)),
                    Type::List(pair) => match self.prune(&pair) {
                        Type::Tuple(ts) if ts.len() == 2 => (CExpr::CallBuiltin(B::ToDict, vec![ce], span), Type::dict(ts[0].clone(), ts[1].clone())),
                        _ => {
                            self.err("E0301", a[0].span, "`dict(...)` needs a list of `(key, value)` tuples");
                            (none(), Type::Unknown)
                        }
                    },
                    Type::Unknown => (none(), Type::Unknown),
                    other => {
                        let shown = self.show(&other);
                        self.err("E0301", a[0].span, format!("cannot build a dict from a `{}`", shown));
                        (none(), Type::Unknown)
                    }
                }
            }
            "tuple" => {
                self.diags.push(Diag::error("E0732", span, "`tuple(...)` is not supported: tuple sizes are fixed at compile time").help("write the tuple directly, `(a, b)`, or keep the data in a list"));
                self.check_args_loosely(args);
                (none(), Type::Unknown)
            }
            "ord" => {
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Int) };
                let (ce, ty) = self.expr(a[0], Some(&Type::Str));
                let ce = self.coerce(ce, &ty, &Type::Str, a[0].span, "`ord` argument");
                (CExpr::CallBuiltin(B::Ord, vec![ce], span), Type::Int)
            }
            "chr" => {
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Str) };
                let (ce, ty) = self.expr(a[0], Some(&Type::Int));
                let ce = self.coerce(ce, &ty, &Type::Int, a[0].span, "`chr` argument");
                (CExpr::CallBuiltin(B::Chr, vec![ce], span), Type::Str)
            }
            "divmod" => {
                let Some(a) = self.positional(name, args, 2, 2, span) else { return (none(), Type::Unknown) };
                let mut ces = Vec::new();
                for x in &a {
                    let (ce, ty) = self.expr(x, Some(&Type::Int));
                    ces.push(self.coerce(ce, &ty, &Type::Int, x.span, "`divmod` argument"));
                }
                (CExpr::CallBuiltin(B::Divmod, ces, span), Type::tuple(vec![Type::Int, Type::Int]))
            }
            "pow" => {
                let Some(a) = self.positional(name, args, 2, 2, span) else { return (none(), Type::Unknown) };
                let (l, lt) = self.expr(a[0], None);
                let (r, rt) = self.expr(a[1], None);
                self.binary_typed(BinOp::Pow, l, lt, r, rt, span, a[0].span, a[1].span)
            }
            "input" => {
                let Some(a) = self.positional(name, args, 0, 1, span) else { return (none(), Type::Str) };
                let prompt = match a.first() {
                    Some(p) => {
                        let (ce, ty) = self.expr(p, Some(&Type::Str));
                        self.coerce(ce, &ty, &Type::Str, p.span, "prompt")
                    }
                    None => CExpr::Const(Value::str("")),
                };
                self.add_effect(FX_IO);
                (CExpr::CallBuiltin(B::Input, vec![prompt], span), Type::Str)
            }
            "exit" | "quit" => {
                let Some(a) = self.positional(name, args, 0, 1, span) else { return (none(), Type::Never) };
                let code = match a.first() {
                    Some(c) => {
                        let (ce, ty) = self.expr(c, Some(&Type::Int));
                        self.coerce(ce, &ty, &Type::Int, c.span, "exit code")
                    }
                    None => CExpr::Const(Value::Int(0)),
                };
                (CExpr::CallBuiltin(B::Exit, vec![code], span), Type::Never)
            }
            "Ok" => {
                let Some(a) = self.positional(name, args, 0, 1, span) else { return (none(), Type::Unknown) };
                let want = expect.and_then(|t| match self.prune(t) {
                    Type::Result(x) => Some((*x).clone()),
                    _ => None,
                });
                match a.first() {
                    Some(v) => {
                        let (ce, ty) = self.expr(v, want.as_ref());
                        let (ce, ty) = match want {
                            Some(w) => (self.coerce(ce, &ty, &w, v.span, "`Ok` value"), w),
                            None => (ce, ty),
                        };
                        (CExpr::MkOk(boxed(ce)), Type::result(ty))
                    }
                    None => (CExpr::MkOk(boxed(none())), Type::result(Type::NoneT)),
                }
            }
            "Err" => {
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Unknown) };
                let (ce, ty) = self.expr(a[0], None);
                let err_ty = Type::class(self.error_class);
                let ce = match self.prune(&ty) {
                    // Err("message") builds an Error.
                    Type::Str => CExpr::New(self.error_class, vec![ce, CExpr::Const(Value::str("error"))]),
                    _ => self.coerce(ce, &ty, &err_ty, a[0].span, "`Err` value"),
                };
                let inner = match expect.map(|t| self.prune(t)) {
                    Some(Type::Result(x)) => (*x).clone(),
                    _ => self.fresh(),
                };
                (CExpr::MkErr(boxed(ce)), Type::result(inner))
            }
            "Some" => {
                let Some(a) = self.positional(name, args, 1, 1, span) else { return (none(), Type::Unknown) };
                let (ce, ty) = self.expr(a[0], None);
                (ce, Type::option(ty))
            }
            "isinstance" | "type" | "hasattr" | "getattr" | "setattr" | "id" | "hash" | "super" | "iter" | "next" => {
                let help = match name {
                    "isinstance" | "type" => "types are known at compile time: use `match` on an enum to branch on alternatives, or `x is None` for optionals",
                    "hasattr" | "getattr" | "setattr" => "fields are fixed by the class declaration; access them directly",
                    "iter" | "next" => "use a `for` loop or index into the list",
                    _ => "this Python built-in does not exist in Iris",
                };
                self.diags.push(Diag::error("E0732", name_span, format!("`{}` is not available in Iris", name)).help(help));
                self.check_args_loosely(args);
                (none(), Type::Unknown)
            }
            "open" => {
                self.diags.push(Diag::error("E0733", name_span, "`open` is not available in Iris").help("read or write whole files: `text = fs.read(path)?`, `fs.write(path, text)?`, `fs.append(path, text)?`"));
                self.check_args_loosely(args);
                (none(), Type::Unknown)
            }
            _ => {
                self.undefined_name(name_span, name);
                self.check_args_loosely(args);
                (none(), Type::Unknown)
            }
        }
    }
}

pub struct CompScope {
    shadowed: Vec<(String, Option<VarInfo>)>,
    saved_narrow: Vec<Option<Type>>,
}

pub fn collect_target_names(t: &ast::Expr, out: &mut HashSet<String>) {
    match &t.kind {
        ExprKind::Name(n) => {
            out.insert(n.clone());
        }
        ExprKind::Tuple(xs) | ExprKind::List(xs) => {
            for x in xs {
                collect_target_names(x, out);
            }
        }
        _ => {}
    }
}
