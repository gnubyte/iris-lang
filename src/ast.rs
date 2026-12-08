//! Abstract syntax tree. Produced by the parser, consumed by the checker.

use crate::diag::Span;
use std::rc::Rc;

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct TypeExpr {
    pub kind: TypeKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum TypeKind {
    /// `int`, `list[int]`, `dict[str, V]`, `Point`, `mod.Point`
    Name(String, Vec<TypeExpr>),
    /// `T?`, `Optional[T]`, `T | None`
    Optional(Box<TypeExpr>),
    /// `fn(A, B) -> R`, `Callable[[A, B], R]`
    Fn(Vec<TypeExpr>, Box<TypeExpr>),
    /// `(A, B)`
    Tuple(Vec<TypeExpr>),
    None,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: Ident,
    pub ty: Option<TypeExpr>,
    pub default: Option<Expr>,
    pub is_mut: bool,
}

#[derive(Clone, Debug)]
pub struct FuncDef {
    pub name: Ident,
    pub type_params: Vec<Ident>,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    /// Declared effects (`uses fs, net`). `uses_span` points at where a `uses`
    /// clause is or should be inserted (just before the colon).
    pub uses: Vec<Ident>,
    pub uses_span: Span,
    pub has_uses: bool,
    pub doc: Option<String>,
    pub body: Vec<Stmt>,
    pub span: Span,
    /// `extern def` (prelude only): no body, implemented by the runtime.
    pub is_extern: bool,
}

#[derive(Clone, Debug)]
pub struct FieldDef {
    pub name: Ident,
    pub ty: TypeExpr,
    pub default: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct ClassDef {
    pub name: Ident,
    pub type_params: Vec<Ident>,
    /// Names in the parenthesised list after the class name (`class Circle(Shape):`), and the
    /// span of that list. The checker accepts interfaces there and rejects anything else.
    pub bases: Vec<Ident>,
    pub bases_span: Span,
    pub fields: Vec<FieldDef>,
    pub methods: Vec<Rc<FuncDef>>,
    pub doc: Option<String>,
    pub span: Span,
    pub is_extern: bool,
}

#[derive(Clone, Debug)]
pub struct VariantDef {
    pub name: Ident,
    pub fields: Vec<(Ident, TypeExpr)>,
}

#[derive(Clone, Debug)]
pub struct EnumDef {
    pub name: Ident,
    pub type_params: Vec<Ident>,
    pub variants: Vec<VariantDef>,
    pub methods: Vec<Rc<FuncDef>>,
    pub doc: Option<String>,
    pub span: Span,
}

/// `interface Shape:` followed by method signatures (`FuncDef`s without a body).
#[derive(Clone, Debug)]
pub struct InterfaceDef {
    pub name: Ident,
    pub type_params: Vec<Ident>,
    pub methods: Vec<Rc<FuncDef>>,
    pub doc: Option<String>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct CheckDef {
    pub expr: Expr,
    pub msg: Option<Expr>,
    /// Source text of the check expression, shown to humans and to the model.
    pub src: String,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct GoalDef {
    pub name: Ident,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub uses: Vec<Ident>,
    pub uses_span: Span,
    pub has_uses: bool,
    pub doc: Option<String>,
    pub settings: Vec<(Ident, Expr)>,
    pub checks: Vec<CheckDef>,
    pub span: Span,
    /// Full source text of the goal declaration (spec hash + prompts).
    pub src: String,
}

#[derive(Clone, Debug)]
pub struct TestDef {
    pub name: String,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ImportDef {
    /// Module name (`import a.b` -> ["a", "b"]).
    pub module: Vec<Ident>,
    pub alias: Option<Ident>,
    /// `from m import a as b, c` -> [(a, Some(b)), (c, None)]; empty for plain `import m`.
    pub names: Vec<(Ident, Option<Ident>)>,
    pub is_from: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    Expr(Expr),
    Assign { target: Expr, ty: Option<TypeExpr>, value: Expr },
    AugAssign { target: Expr, op: BinOp, value: Expr },
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    For { target: Expr, iter: Expr, iter_mut: bool, body: Vec<Stmt> },
    Return(Option<Expr>),
    Break,
    Continue,
    Pass,
    Assert { cond: Expr, msg: Option<Expr> },
    Match { subject: Expr, arms: Vec<MatchArm> },
    Del(Expr),
    FuncDef(Rc<FuncDef>),
    ClassDef(Rc<ClassDef>),
    EnumDef(Rc<EnumDef>),
    InterfaceDef(Rc<InterfaceDef>),
    GoalDef(Rc<GoalDef>),
    TestDef(Rc<TestDef>),
    Import(ImportDef),
    /// A statement that failed to parse; already reported.
    Error,
}

#[derive(Clone, Debug)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Pattern {
    pub kind: PatKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum PatKind {
    Wildcard,
    /// Bare name: a binding, unless it resolves to an enum variant of the subject type.
    Name(Ident),
    /// Literal value (int, float, str, bool), possibly negative.
    Lit(Expr),
    None,
    /// `Variant(p, q)`, `Enum.Variant(p)`, `Ok(p)`, `Err(p)`, `Some(p)`; also dotted value `Enum.Variant`.
    Ctor { path: Vec<Ident>, args: Vec<(Option<Ident>, Pattern)>, has_parens: bool },
    Tuple(Vec<Pattern>),
    Or(Vec<Pattern>),
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Arg {
    pub name: Option<Ident>,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub struct CompClause {
    pub target: Expr,
    pub iter: Expr,
    pub conds: Vec<Expr>,
}

#[derive(Clone, Debug)]
pub enum FPart {
    Lit(String),
    /// `{expr!r:spec}`
    Expr { expr: Box<Expr>, conv: Option<char>, spec: Option<String> },
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Str(String),
    FStr(Vec<FPart>),
    Bool(bool),
    None,
    Ellipsis,
    Name(String),
    Attr(Box<Expr>, Ident),
    Index(Box<Expr>, Box<Expr>),
    Slice(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>, Option<Box<Expr>>),
    Call { func: Box<Expr>, args: Vec<Arg> },
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// Chained comparison: `a < b <= c`.
    Compare(Box<Expr>, Vec<(CmpOp, Expr)>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    IfExp { cond: Box<Expr>, then: Box<Expr>, els: Box<Expr> },
    List(Vec<Expr>),
    Tuple(Vec<Expr>),
    Dict(Vec<(Expr, Expr)>),
    Set(Vec<Expr>),
    ListComp { elt: Box<Expr>, clauses: Vec<CompClause> },
    SetComp { elt: Box<Expr>, clauses: Vec<CompClause> },
    DictComp { key: Box<Expr>, value: Box<Expr>, clauses: Vec<CompClause> },
    Lambda { params: Vec<Ident>, body: Box<Expr> },
    /// Postfix `?`: propagate `Err` / `None`.
    Try(Box<Expr>),
    Await(Box<Expr>),
    Spawn(Box<Expr>),
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Pos,
    Invert,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

impl BinOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::FloorDiv => "//",
            BinOp::Mod => "%",
            BinOp::Pow => "**",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    NotIn,
    Is,
    IsNot,
}

impl CmpOp {
    pub fn symbol(self) -> &'static str {
        match self {
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
            CmpOp::In => "in",
            CmpOp::NotIn => "not in",
            CmpOp::Is => "is",
            CmpOp::IsNot => "is not",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Module {
    pub file: u16,
    pub stmts: Vec<Stmt>,
}
