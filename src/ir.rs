//! Core IR: the fully resolved, type-checked form of a program.
//!
//! The checker elaborates the AST into this tree (names -> slots, calls ->
//! targets, implicit conversions made explicit). The interpreter executes it
//! directly; future ahead-of-time backends (WASM, native) consume the same IR.

use crate::ast::{BinOp, CmpOp};
use crate::diag::{Sources, Span};
use crate::types::{Meta, Type};
use crate::value::Value;

pub type FnId = u32;

macro_rules! builtins {
    ($($variant:ident = $name:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum B { $($variant),* }
        pub fn builtin_by_name(name: &str) -> Option<B> {
            match name { $($name => Some(B::$variant),)* _ => None }
        }
        pub fn builtin_name(b: B) -> &'static str {
            match b { $(B::$variant => $name),* }
        }
    };
}

builtins! {
    // ---- special-cased global functions (typed by the checker) ----
    Print = "print", EPrint = "eprint", Len = "len", ToStr = "str", Repr = "repr",
    ParseInt = "int(str)", ParseFloat = "float(str)", FloatToInt = "int(float)", BoolToInt = "int(bool)",
    Truth = "bool", Abs = "abs", MinOf = "min", MaxOf = "max", MinKey = "min(key)", MaxKey = "max(key)",
    Sum = "sum", RangeList = "range", Sorted = "sorted", SortedKey = "sorted(key)", Reversed = "reversed",
    Enumerate = "enumerate", Zip2 = "zip", Zip3 = "zip3", Any = "any", All = "all",
    Round = "round", RoundN = "round(n)", ToList = "list", ToSet = "set", ToDict = "dict", ToTuple = "tuple",
    Ord = "ord", Chr = "chr", Divmod = "divmod", Input = "input", Exit = "exit",
    DictGet = "dict.get", DictGetOr = "dict.get(default)", DictPop = "dict.pop", DictPopOr = "dict.pop(default)",
    ListSort = "list.sort", ListSortKey = "list.sort(key)",
    // ---- str ----
    StrUpper = "str.upper", StrLower = "str.lower", StrStrip = "str.strip", StrLstrip = "str.lstrip", StrRstrip = "str.rstrip",
    StrSplit = "str.split", StrSplitlines = "str.splitlines", StrJoin = "str.join", StrReplace = "str.replace",
    StrStartswith = "str.startswith", StrEndswith = "str.endswith", StrFind = "str.find", StrRfind = "str.rfind",
    StrIndex = "str.index", StrCount = "str.count", StrIsdigit = "str.isdigit", StrIsalpha = "str.isalpha",
    StrIsalnum = "str.isalnum", StrIsspace = "str.isspace", StrIsupper = "str.isupper", StrIslower = "str.islower",
    StrTitle = "str.title", StrCapitalize = "str.capitalize", StrZfill = "str.zfill", StrLjust = "str.ljust",
    StrRjust = "str.rjust", StrCenter = "str.center", StrRemoveprefix = "str.removeprefix", StrRemovesuffix = "str.removesuffix",
    // ---- list ----
    ListAppend = "list.append", ListExtend = "list.extend", ListInsert = "list.insert", ListPop = "list.pop",
    ListRemove = "list.remove", ListClear = "list.clear", ListReverse = "list.reverse", ListIndex = "list.index",
    ListCount = "list.count", ListCopy = "list.copy",
    // ---- dict ----
    DictKeys = "dict.keys", DictValues = "dict.values", DictItems = "dict.items", DictSetdefault = "dict.setdefault",
    DictUpdate = "dict.update", DictClear = "dict.clear", DictCopy = "dict.copy",
    // ---- set ----
    SetAdd = "set.add", SetRemove = "set.remove", SetDiscard = "set.discard", SetClear = "set.clear",
    SetUnion = "set.union", SetIntersection = "set.intersection", SetDifference = "set.difference",
    SetIssubset = "set.issubset", SetIssuperset = "set.issuperset", SetCopy = "set.copy",
    // ---- Option / Result ----
    OptUnwrap = "Option.unwrap", OptUnwrapOr = "Option.unwrap_or", OptIsSome = "Option.is_some", OptIsNone = "Option.is_none",
    ResUnwrap = "Result.unwrap", ResUnwrapOr = "Result.unwrap_or", ResExpect = "Result.expect", ResIsOk = "Result.is_ok",
    ResIsErr = "Result.is_err", ResOk = "Result.ok", ResErr = "Result.err",
    // ---- Json ----
    JsonGet = "Json.get", JsonAt = "Json.at", JsonAsStr = "Json.as_str", JsonAsInt = "Json.as_int", JsonAsFloat = "Json.as_float",
    JsonAsBool = "Json.as_bool", JsonAsList = "Json.as_list", JsonAsDict = "Json.as_dict", JsonIsNull = "Json.is_null",
    JsonKeys = "Json.keys",
    // ---- math ----
    MathSqrt = "math.sqrt", MathFloor = "math.floor", MathCeil = "math.ceil", MathTrunc = "math.trunc",
    MathSin = "math.sin", MathCos = "math.cos", MathTan = "math.tan", MathAsin = "math.asin", MathAcos = "math.acos",
    MathAtan = "math.atan", MathAtan2 = "math.atan2", MathExp = "math.exp", MathLog = "math.log", MathLog2 = "math.log2",
    MathLog10 = "math.log10", MathPow = "math.pow", MathFabs = "math.fabs", MathHypot = "math.hypot",
    MathIsnan = "math.isnan", MathIsinf = "math.isinf", MathRadians = "math.radians", MathDegrees = "math.degrees",
    MathGcd = "math.gcd",
    // ---- json ----
    JsonLoads = "json.loads", JsonDumps = "json.dumps",
    // ---- fs ----
    FsRead = "fs.read", FsWrite = "fs.write", FsAppend = "fs.append", FsExists = "fs.exists", FsIsDir = "fs.is_dir",
    FsList = "fs.list", FsRemove = "fs.remove", FsMkdir = "fs.mkdir",
    // ---- time / rand / env / proc ----
    TimeNow = "time.now", TimeTime = "time.time", TimeMonotonic = "time.monotonic", TimeSleep = "time.sleep",
    RandRandom = "rand.random", RandRandint = "rand.randint", RandUniform = "rand.uniform", RandChoice = "rand.choice",
    RandShuffle = "rand.shuffle", RandSeed = "rand.seed",
    EnvArgs = "env.args", EnvGet = "env.get",
    ProcRun = "proc.run",
    // ---- http ----
    HttpRequest = "http.request", HttpListen = "http.listen", HttpParseForm = "http.parse_form",
    HttpUrlEncode = "http.url_encode", HttpUrlDecode = "http.url_decode",
    ServerAccept = "Server.accept", ServerReply = "Server.reply", ServerClose = "Server.close",
    // ---- ui ----
    UiOn = "ui.on",
    // ---- llm ----
    LlmAsk = "llm.ask",
    // ---- browser ----
    BrowserOpen = "browser.open",
    PageGoto = "Page.goto", PageClick = "Page.click", PageFill = "Page.fill", PageSelect = "Page.select",
    PageCheck = "Page.check", PagePress = "Page.press", PageText = "Page.text", PageValue = "Page.value",
    PageExists = "Page.exists", PageUrl = "Page.url", PageTitle = "Page.title", PageHtml = "Page.html",
    PageEval = "Page.eval", PageWaitFor = "Page.wait_for", PageScreenshot = "Page.screenshot",
    PageEntered = "Page.entered", PageTrail = "Page.trail", PageSnapshot = "Page.snapshot", PageClose = "Page.close",
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    Local(u32),
    Global(u32),
}

#[derive(Clone, Debug)]
pub enum Step {
    Field(u32),
    Index(CExpr, Span),
}

/// An assignable location: a variable plus a path of fields/indices.
#[derive(Clone, Debug)]
pub struct Place {
    pub root: Root,
    pub path: Vec<Step>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FmtSpec {
    pub fill: char,
    pub align: Option<char>,
    pub sign: Option<char>,
    pub zero: bool,
    pub width: usize,
    pub comma: bool,
    pub precision: Option<usize>,
    pub ty: Option<char>,
}

#[derive(Clone, Debug)]
pub enum FPartC {
    Lit(String),
    /// expression, repr-conversion flag, format spec
    Expr(CExpr, bool, Option<FmtSpec>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompKind {
    List,
    Set,
    Dict,
}

#[derive(Clone, Debug)]
pub struct CClause {
    pub pat: CPat,
    pub iter: CExpr,
    pub conds: Vec<CExpr>,
}

#[derive(Clone, Debug)]
pub struct Comp {
    pub kind: CompKind,
    pub elt: CExpr,
    pub val: Option<CExpr>,
    pub clauses: Vec<CClause>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TryKind {
    /// `Result` operand: on `Err`, return it from the enclosing function.
    Result,
    /// Optional operand: on `None`, return `None`.
    Option,
}

#[derive(Clone, Debug)]
pub enum CExpr {
    Const(Value),
    Local(u32),
    Global(u32),
    /// Evaluate, store into a local slot, and yield the value (chained comparisons).
    Tee(u32, Box<CExpr>),
    Bin(BinOp, Box<CExpr>, Box<CExpr>, Span),
    Neg(Box<CExpr>, Span),
    Invert(Box<CExpr>),
    Cmp(CmpOp, Box<CExpr>, Box<CExpr>),
    In(Box<CExpr>, Box<CExpr>, bool),
    And(Box<CExpr>, Box<CExpr>),
    Or(Box<CExpr>, Box<CExpr>),
    Not(Box<CExpr>),
    /// Runtime truthiness (non-empty / not None) as a bool.
    Truthy(Box<CExpr>),
    /// `a or b` yielding a value: `a` if truthy, else `b`.
    OrElse(Box<CExpr>, Box<CExpr>),
    /// `a or b` on an optional: `a` unless it is `None`, else `b`.
    Coalesce(Box<CExpr>, Box<CExpr>),
    IfExp(Box<CExpr>, Box<CExpr>, Box<CExpr>),
    /// Static call. The third field lists `mut` arguments: (param index, caller place).
    Call(FnId, Vec<CExpr>, Vec<(u32, Place)>, Span),
    /// Interface method call: (interface, method index, arguments with the receiver first,
    /// `mut` write-backs as for `Call`). The function is looked up at run time in
    /// `Meta.ifaces[interface]` by the receiver's class or enum id.
    CallMethod(u32, u32, Vec<CExpr>, Vec<(u32, Place)>, Span),
    CallBuiltin(B, Vec<CExpr>, Span),
    /// Builtin that mutates its first argument in place.
    CallBuiltinMut(B, Place, Vec<CExpr>, Span),
    CallValue(Box<CExpr>, Vec<CExpr>, Span),
    CallGoal(u32, Vec<CExpr>, Span),
    Closure(FnId, Vec<CExpr>),
    New(u32, Vec<CExpr>),
    Variant(u32, u32, Vec<CExpr>),
    Field(Box<CExpr>, u32),
    Index(Box<CExpr>, Box<CExpr>, Span),
    Slice(Box<CExpr>, Option<Box<CExpr>>, Option<Box<CExpr>>, Option<Box<CExpr>>, Span),
    List(Vec<CExpr>),
    Tuple(Vec<CExpr>),
    Set(Vec<CExpr>),
    Dict(Vec<(CExpr, CExpr)>),
    Comp(Box<Comp>),
    FStr(Vec<FPartC>),
    MkOk(Box<CExpr>),
    MkErr(Box<CExpr>),
    Try(Box<CExpr>, TryKind),
    ToFloat(Box<CExpr>),
    /// Parse JSON text into a value of the given type: `json.parse(text, T)`.
    Decode(Box<CExpr>, Type, Span),
    Spawn(Box<CExpr>, Span),
    Await(Box<CExpr>, Span),
}

#[derive(Clone, Debug)]
pub enum CPat {
    Wild,
    Bind(Root),
    /// Bind when the value is not `None` (a name pattern on an optional subject).
    BindSome(Root),
    Lit(Value),
    IsNone,
    Variant(u32, Vec<CPat>),
    Ok(Box<CPat>),
    Err(Box<CPat>),
    Tuple(Vec<CPat>),
    Or(Vec<CPat>),
}

#[derive(Clone, Debug)]
pub struct Arm {
    pub pat: CPat,
    pub guard: Option<CExpr>,
    pub body: Vec<CStmt>,
}

#[derive(Clone, Debug)]
pub enum CStmt {
    Expr(CExpr),
    Store(Root, CExpr),
    StorePlace(Place, CExpr, Span),
    Unpack(CPat, CExpr, Span),
    If(CExpr, Vec<CStmt>, Vec<CStmt>),
    While(CExpr, Vec<CStmt>),
    ForRange { var: Root, start: CExpr, stop: CExpr, step: CExpr, body: Vec<CStmt>, span: Span },
    ForEach { pat: CPat, iter: CExpr, body: Vec<CStmt>, span: Span },
    /// `for x in mut xs:` — iterate in place; mutations to `x` are written back.
    ForEachMut { var: Root, place: Place, body: Vec<CStmt>, span: Span },
    Return(Option<CExpr>),
    Break,
    Continue,
    Assert(CExpr, Option<CExpr>, Span, String),
    Match(CExpr, Vec<Arm>, Span),
    /// `del container[key]`
    Del(Place, CExpr, Span),
}

#[derive(Clone, Debug)]
pub struct ParamInfo {
    pub name: String,
    pub ty: Type,
    pub is_mut: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Function {
    pub name: String,
    pub params: Vec<ParamInfo>,
    pub ret: Type,
    pub nslots: u32,
    pub body: Vec<CStmt>,
    /// Slots that receive captured values when called as a closure.
    pub capture_slots: Vec<u32>,
    pub effects: u32,
    pub span: Span,
    pub doc: Option<String>,
    /// Implemented by the runtime (prelude `def` without a body).
    pub builtin: Option<B>,
    /// Static type of every frame slot (`Unknown` for compiler temporaries).
    /// Ahead-of-time compilation uses it to keep ints, floats and bools unboxed.
    pub slot_types: Vec<Type>,
    /// Machine code for this function, when the program was compiled ahead of time.
    pub native: Option<crate::native::NativeFn>,
}

impl Default for Type {
    fn default() -> Type {
        Type::NoneT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalMode {
    /// The model answers with a value of the goal's return type, per call.
    Value,
    /// The model writes an Iris function once; it is compiled, checked and frozen.
    Code,
    /// The model acts through tools step by step; the end state is measured.
    Actions,
}

/// How a `check` is measured. Splitting a check into parts lets the engine
/// report the actual values and a numeric distance, not just pass/fail.
#[derive(Clone, Debug)]
pub enum CheckPlan {
    Cmp { op: CmpOp, lhs: CExpr, rhs: CExpr, lhs_src: String, rhs_src: String },
    In { item: CExpr, container: CExpr, negated: bool, item_src: String, container_src: String },
    All(Vec<CheckPlan>),
    /// `all(<inner> for <targets> in <iter> if <conds>)`: each element is measured on its own.
    ForAll { clauses: Vec<CClause>, inner: Box<CheckPlan>, binds: Vec<(String, Root)> },
    Bool(CExpr),
}

#[derive(Clone, Debug)]
pub struct CheckInfo {
    pub src: String,
    pub msg: Option<CExpr>,
    pub plan: CheckPlan,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct GoalInfo {
    pub name: String,
    pub params: Vec<ParamInfo>,
    pub ret: Type,
    pub doc: String,
    /// Full source of the goal declaration.
    pub src: String,
    pub mode: GoalMode,
    pub settings: Vec<(String, CExpr)>,
    pub checks: Vec<CheckInfo>,
    /// Frame size for evaluating settings/checks; params occupy the first slots.
    pub nslots: u32,
    /// Slot holding `result` while checks run.
    pub result_slot: u32,
    /// Code mode: the function implementing the goal (frozen or candidate), if present.
    pub impl_fn: Option<FnId>,
    /// Effects the solver (model-written code or model actions) is allowed to use.
    pub allowed_effects: u32,
    pub span: Span,
    pub module: usize,
}

#[derive(Clone, Debug)]
pub struct TestInfo {
    pub name: String,
    pub func: FnId,
    pub span: Span,
}

#[derive(Clone, Debug, Default)]
pub struct Program {
    pub fns: Vec<Function>,
    pub meta: Meta,
    pub goals: Vec<GoalInfo>,
    pub tests: Vec<TestInfo>,
    pub global_names: Vec<String>,
    pub global_types: Vec<Type>,
    /// Module initialisers (top-level statements), in dependency order. The last one is the entry module.
    pub inits: Vec<FnId>,
    /// Per module, only its top-level `name = value` statements (run for tests and build-time checks).
    pub const_inits: Vec<FnId>,
    /// `def main()` of the entry module, called automatically when the entry module has no top-level code.
    pub main_fn: Option<FnId>,
    pub entry_has_code: bool,
    pub sources: Sources,
    pub error_class: u32,
    pub class_ids: std::collections::HashMap<String, u32>,
}

impl Program {
    pub fn class_id(&self, name: &str) -> u32 {
        self.class_ids.get(name).copied().unwrap_or(0)
    }
    pub fn goal_by_name(&self, name: &str) -> Option<usize> {
        self.goals.iter().position(|g| g.name == name)
    }
}
