//! Recursive-descent parser for Iris (a statically typed Python dialect).
//!
//! The parser recovers at statement boundaries so one run reports every
//! independent syntax error, and it recognises common Python/JS habits that
//! are not Iris (`try/except`, `__init__`, `else if`, `x++`, ...) with a
//! targeted message and, where the rewrite is mechanical, a fix.

use crate::ast::*;
use crate::diag::{Diag, Edit, Span};
use crate::lexer::{lex, FPiece, Kw, Tok, Token};
use std::rc::Rc;

type PResult<T> = Result<T, ()>;

pub struct Parser<'a> {
    src: &'a str,
    file: u16,
    toks: Vec<Token>,
    pos: usize,
    pub diags: Vec<Diag>,
    prelude: bool,
}

pub fn parse_module(src: &str, file: u16, prelude: bool) -> (Module, Vec<Diag>) {
    let (toks, diags) = lex(src, file, 0, false);
    let mut p = Parser { src, file, toks, pos: 0, diags, prelude };
    let mut stmts = Vec::new();
    while !p.at_eof() {
        if matches!(p.peek(), Tok::Newline | Tok::Dedent) {
            p.bump();
            continue;
        }
        stmts.push(p.parse_stmt());
    }
    (Module { file, stmts }, p.diags)
}

fn describe(tok: &Tok) -> String {
    match tok {
        Tok::Int(_) | Tok::Float(_) => "a number".to_string(),
        Tok::Str(_) | Tok::FStr(_) => "a string".to_string(),
        Tok::Name(n) => format!("`{}`", n),
        Tok::Kw(k) => format!("`{}`", format!("{:?}", k).to_lowercase()),
        Tok::Op(o) => format!("`{}`", o),
        Tok::Newline => "end of line".to_string(),
        Tok::Indent => "an indented block".to_string(),
        Tok::Dedent => "end of block".to_string(),
        Tok::Eof => "end of file".to_string(),
    }
}

impl<'a> Parser<'a> {
    // ---------------------------------------------------------------- helpers

    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn peek_n(&self, n: usize) -> &Tok {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)].tok
    }
    fn span(&self) -> Span {
        self.toks[self.pos].span
    }
    fn prev_span(&self) -> Span {
        self.toks[self.pos.saturating_sub(1)].span
    }
    fn at_eof(&self) -> bool {
        matches!(self.peek(), Tok::Eof)
    }
    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }
    fn at_op(&self, op: &str) -> bool {
        matches!(self.peek(), Tok::Op(o) if *o == op)
    }
    fn op_at(&self, n: usize, op: &str) -> bool {
        matches!(self.peek_n(n), Tok::Op(o) if *o == op)
    }
    fn eat_op(&mut self, op: &str) -> bool {
        if self.at_op(op) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn at_kw(&self, kw: Kw) -> bool {
        matches!(self.peek(), Tok::Kw(k) if *k == kw)
    }
    fn eat_kw(&mut self, kw: Kw) -> bool {
        if self.at_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn at_name(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Name(n) if n == s)
    }
    fn at_line_end(&self) -> bool {
        matches!(self.peek(), Tok::Newline | Tok::Eof | Tok::Dedent)
    }
    fn snippet(&self, span: Span) -> String {
        self.src.get(span.lo as usize..span.hi as usize).unwrap_or("").to_string()
    }

    fn fail<T>(&mut self, d: Diag) -> PResult<T> {
        self.diags.push(d);
        Err(())
    }

    fn unexpected<T>(&mut self, expected: &str) -> PResult<T> {
        let found = describe(self.peek());
        let sp = self.span();
        let mut d = Diag::error("E0101", sp, format!("expected {}, found {}", expected, found));
        if self.at_op("{") {
            d = d.help("Iris uses `:` and indentation for blocks, like Python — not braces");
        }
        self.fail(d)
    }

    fn expect_op(&mut self, op: &str) -> PResult<Span> {
        if self.at_op(op) {
            Ok(self.bump().span)
        } else {
            self.unexpected(&format!("`{}`", op))
        }
    }

    fn expect_ident(&mut self, what: &str) -> PResult<Ident> {
        match self.peek().clone() {
            Tok::Name(name) => {
                let span = self.bump().span;
                Ok(Ident { name, span })
            }
            _ => self.unexpected(what),
        }
    }

    fn expect_newline(&mut self) -> PResult<()> {
        match self.peek() {
            Tok::Newline => {
                self.bump();
                Ok(())
            }
            Tok::Eof | Tok::Dedent => Ok(()),
            _ => self.unexpected("end of line"),
        }
    }

    /// Skip to the start of the next statement after a syntax error.
    fn recover_stmt(&mut self, started_at: usize) {
        if self.pos == started_at && !self.at_eof() {
            self.bump();
        }
        while !matches!(self.peek(), Tok::Newline | Tok::Eof) {
            if matches!(self.peek(), Tok::Dedent) {
                return;
            }
            self.bump();
        }
        if matches!(self.peek(), Tok::Newline) {
            self.bump();
        }
        if matches!(self.peek(), Tok::Indent) {
            self.skip_block();
        }
    }

    fn skip_block(&mut self) {
        let mut depth = 0i32;
        loop {
            match self.peek() {
                Tok::Indent => depth += 1,
                Tok::Dedent => {
                    depth -= 1;
                    if depth <= 0 {
                        self.bump();
                        return;
                    }
                }
                Tok::Eof => return,
                _ => {}
            }
            self.bump();
        }
    }

    // ------------------------------------------------------------- statements

    pub fn parse_stmt(&mut self) -> Stmt {
        let start = self.span();
        let before = self.pos;
        match self.parse_stmt_kind() {
            Ok(kind) => Stmt { kind, span: start.to(self.prev_span()) },
            Err(()) => {
                self.recover_stmt(before);
                Stmt { kind: StmtKind::Error, span: start }
            }
        }
    }

    fn parse_block(&mut self) -> PResult<Vec<Stmt>> {
        if matches!(self.peek(), Tok::Newline) {
            self.bump();
            if !matches!(self.peek(), Tok::Indent) {
                let sp = self.prev_span();
                self.diags.push(Diag::error("E0107", sp, "expected an indented block").help("indent the body by 4 spaces; use `pass` for an empty body"));
                return Ok(Vec::new());
            }
            self.bump();
            let mut stmts = Vec::new();
            while !matches!(self.peek(), Tok::Dedent | Tok::Eof) {
                if matches!(self.peek(), Tok::Newline) {
                    self.bump();
                    continue;
                }
                stmts.push(self.parse_stmt());
            }
            if matches!(self.peek(), Tok::Dedent) {
                self.bump();
            }
            Ok(stmts)
        } else if self.at_eof() {
            self.unexpected("a statement")
        } else {
            Ok(vec![self.parse_stmt()])
        }
    }

    fn looks_like_match(&self) -> bool {
        // `match <expr>:` NEWLINE INDENT `case` ...
        let mut i = self.pos + 1;
        if matches!(self.toks[i.min(self.toks.len() - 1)].tok, Tok::Op("=") | Tok::Newline | Tok::Eof) {
            return false;
        }
        while i < self.toks.len() {
            match &self.toks[i].tok {
                Tok::Newline => {
                    let colon_before = matches!(self.toks[i - 1].tok, Tok::Op(":"));
                    let indent_after = matches!(self.toks.get(i + 1).map(|t| &t.tok), Some(Tok::Indent));
                    let case_after = matches!(self.toks.get(i + 2).map(|t| &t.tok), Some(Tok::Name(n)) if n == "case");
                    return colon_before && indent_after && case_after;
                }
                Tok::Eof => return false,
                _ => i += 1,
            }
        }
        false
    }

    fn parse_stmt_kind(&mut self) -> PResult<StmtKind> {
        match self.peek().clone() {
            Tok::Indent => {
                let sp = self.span();
                self.diags.push(Diag::error("E0108", sp, "unexpected indentation").help("this line is indented more than the block it belongs to"));
                self.bump();
                let mut stmts = Vec::new();
                while !matches!(self.peek(), Tok::Dedent | Tok::Eof) {
                    if matches!(self.peek(), Tok::Newline) {
                        self.bump();
                        continue;
                    }
                    stmts.push(self.parse_stmt());
                }
                if matches!(self.peek(), Tok::Dedent) {
                    self.bump();
                }
                let cond = Expr { kind: ExprKind::Bool(true), span: sp };
                Ok(StmtKind::If { cond, then: stmts, els: Vec::new() })
            }
            Tok::Op("@") => {
                self.parse_decorator()?;
                self.parse_stmt_kind()
            }
            Tok::Kw(Kw::Async) => {
                let sp = self.span();
                let next = self.toks[(self.pos + 1).min(self.toks.len() - 1)].span;
                self.diags.push(
                    Diag::error("E0709", sp, "`async` is not needed in Iris: any function can wait on I/O")
                        .help("write a plain `def`; run things concurrently with `spawn f(x)` and `await task`")
                        .fix("remove `async`", Span::new(sp.file, sp.lo, next.lo), "", true),
                );
                self.bump();
                self.parse_stmt_kind()
            }
            Tok::Kw(Kw::Def) => Ok(StmtKind::FuncDef(Rc::new(self.parse_def(false)?))),
            Tok::Kw(Kw::Class) => self.parse_class(false),
            Tok::Kw(Kw::If) => self.parse_if(),
            Tok::Kw(Kw::While) => {
                self.bump();
                let cond = self.parse_expr()?;
                self.expect_op(":")?;
                let body = self.parse_block()?;
                self.reject_loop_else()?;
                Ok(StmtKind::While { cond, body })
            }
            Tok::Kw(Kw::For) => {
                self.bump();
                let target = self.parse_target_list()?;
                if !self.eat_kw(Kw::In) {
                    return self.unexpected("`in`");
                }
                let iter_mut = if self.at_name("mut") && !matches!(self.peek_n(1), Tok::Op(":") | Tok::Op(".") | Tok::Op("[") | Tok::Op("(")) {
                    self.bump();
                    true
                } else {
                    false
                };
                let iter = self.parse_expr_list()?;
                self.expect_op(":")?;
                let body = self.parse_block()?;
                self.reject_loop_else()?;
                Ok(StmtKind::For { target, iter, iter_mut, body })
            }
            Tok::Kw(Kw::Return) => {
                self.bump();
                let value = if self.at_line_end() { None } else { Some(self.parse_expr_list()?) };
                self.expect_newline()?;
                Ok(StmtKind::Return(value))
            }
            Tok::Kw(Kw::Break) => {
                self.bump();
                self.expect_newline()?;
                Ok(StmtKind::Break)
            }
            Tok::Kw(Kw::Continue) => {
                self.bump();
                self.expect_newline()?;
                Ok(StmtKind::Continue)
            }
            Tok::Kw(Kw::Pass) => {
                self.bump();
                self.expect_newline()?;
                Ok(StmtKind::Pass)
            }
            Tok::Kw(Kw::Assert) => {
                self.bump();
                let cond = self.parse_expr()?;
                let msg = if self.eat_op(",") { Some(self.parse_expr()?) } else { None };
                self.expect_newline()?;
                Ok(StmtKind::Assert { cond, msg })
            }
            Tok::Kw(Kw::Del) => {
                self.bump();
                let target = self.parse_expr()?;
                self.expect_newline()?;
                Ok(StmtKind::Del(target))
            }
            Tok::Kw(Kw::Import) | Tok::Kw(Kw::From) => self.parse_import(),
            Tok::Kw(Kw::Try) => self.parse_try(),
            Tok::Kw(Kw::Raise) => {
                let sp = self.span();
                self.bump();
                if !self.at_line_end() {
                    let _ = self.parse_expr_list()?;
                    if self.eat_kw(Kw::From) {
                        let _ = self.parse_expr()?;
                    }
                }
                self.diags.push(
                    Diag::error("E0711", sp, "Iris has no exceptions: `raise` is not supported")
                        .help("return an error value: `return Err(\"message\")` from a function declared `-> Result[T]`; use `assert cond, \"message\"` for bugs"),
                );
                self.expect_newline()?;
                Ok(StmtKind::Error)
            }
            Tok::Kw(Kw::With) => self.parse_with(),
            Tok::Kw(Kw::Global) | Tok::Kw(Kw::Nonlocal) => {
                let sp = self.span();
                self.diags.push(
                    Diag::error("E0713", sp, "`global`/`nonlocal` are not supported: functions cannot rebind outer variables")
                        .help("pass the value as a parameter (use `mut name: T` to update the caller's value) or return the new value"),
                );
                Err(())
            }
            Tok::Kw(Kw::Yield) => {
                let sp = self.span();
                self.diags.push(Diag::error("E0714", sp, "generators (`yield`) are not supported").help("build and return a `list[T]` instead"));
                Err(())
            }
            Tok::Kw(Kw::Elif) | Tok::Kw(Kw::Else) | Tok::Kw(Kw::Except) | Tok::Kw(Kw::Finally) => {
                let what = describe(self.peek());
                let sp = self.span();
                self.fail(Diag::error("E0101", sp, format!("{} without a matching block before it", what)))
            }
            Tok::Name(n) => {
                match n.as_str() {
                    "match" if self.looks_like_match() => return self.parse_match(),
                    "enum" if matches!(self.peek_n(1), Tok::Name(_)) && (self.op_at(2, ":") || self.op_at(2, "(") || self.op_at(2, "[")) => return self.parse_enum(),
                    "interface" | "protocol" | "trait" if matches!(self.peek_n(1), Tok::Name(_)) && (self.op_at(2, ":") || self.op_at(2, "(") || self.op_at(2, "[")) => return self.parse_interface(),
                    "goal" if matches!(self.peek_n(1), Tok::Name(_)) && self.op_at(2, "(") => return self.parse_goal(),
                    "test" if matches!(self.peek_n(1), Tok::Str(_)) => return self.parse_test(),
                    "extern" if self.prelude => {
                        self.bump();
                        if self.at_kw(Kw::Class) {
                            return self.parse_class(true);
                        }
                        return Ok(StmtKind::FuncDef(Rc::new(self.parse_def(true)?)));
                    }
                    "let" | "const" | "var" if matches!(self.peek_n(1), Tok::Name(_)) => {
                        let sp = self.span();
                        let next = self.toks[self.pos + 1].span;
                        self.diags.push(
                            Diag::error("E0706", sp, format!("`{}` is not an Iris keyword: variables are created by assignment", n))
                                .fix(format!("remove `{}`", n), Span::new(sp.file, sp.lo, next.lo), "", true),
                        );
                        self.bump();
                    }
                    "function" | "func" | "fn" | "fun" if matches!(self.peek_n(1), Tok::Name(_)) && self.op_at(2, "(") => {
                        let sp = self.span();
                        self.diags.push(Diag::error("E0705", sp, format!("functions are declared with `def`, not `{}`", n)).fix("use `def`", sp, "def", true));
                        // Reinterpret as `def`.
                        self.toks[self.pos].tok = Tok::Kw(Kw::Def);
                        return Ok(StmtKind::FuncDef(Rc::new(self.parse_def(false)?)));
                    }
                    _ => {}
                }
                self.parse_simple()
            }
            _ => self.parse_simple(),
        }
    }

    fn reject_loop_else(&mut self) -> PResult<()> {
        if self.at_kw(Kw::Else) {
            let sp = self.span();
            return self.fail(Diag::error("E0717", sp, "`else` on loops is not supported").help("set a flag variable before `break` and test it after the loop"));
        }
        Ok(())
    }

    fn parse_decorator(&mut self) -> PResult<()> {
        let start = self.span();
        self.bump(); // @
        let mut name = self.expect_ident("a decorator name")?.name;
        while self.eat_op(".") {
            name = self.expect_ident("a name")?.name;
        }
        if self.at_op("(") {
            let mut depth = 0;
            loop {
                if self.at_op("(") {
                    depth += 1;
                } else if self.at_op(")") {
                    depth -= 1;
                    if depth == 0 {
                        self.bump();
                        break;
                    }
                } else if self.at_line_end() {
                    break;
                }
                self.bump();
            }
        }
        let end = self.span();
        self.expect_newline()?;
        if !matches!(name.as_str(), "dataclass" | "staticmethod") {
            let line = Span::new(start.file, start.lo, end.hi);
            let mut d = Diag::error("E0702", line, format!("decorators are not supported (`@{}`)", name));
            if matches!(name.as_str(), "abstractmethod" | "override" | "final" | "runtime_checkable") {
                // Typing-only markers: there is nothing to replace them with.
                let next = self.span();
                d = d
                    .help("no marker is needed: an `interface` lists the methods, and a class provides one by defining it")
                    .fix("remove the decorator", Span::new(start.file, start.lo, next.lo.max(end.hi)), "", true);
            } else {
                d = d.help("Iris classes are plain typed records (like `@dataclass`) with methods; call helper functions explicitly");
            }
            self.diags.push(d);
        }
        Ok(())
    }

    fn parse_if(&mut self) -> PResult<StmtKind> {
        self.bump(); // if / elif
        let cond = self.parse_expr()?;
        self.expect_op(":")?;
        let then = self.parse_block()?;
        let els = if self.at_kw(Kw::Elif) {
            let start = self.span();
            let kind = self.parse_if()?;
            vec![Stmt { kind, span: start.to(self.prev_span()) }]
        } else if self.at_kw(Kw::Else) {
            let else_span = self.span();
            self.bump();
            if self.at_kw(Kw::If) {
                let if_span = self.span();
                self.diags.push(
                    Diag::error("E0707", else_span.to(if_span), "`else if` is spelled `elif` in Iris").fix("use `elif`", else_span.to(if_span), "elif", true),
                );
                let start = self.span();
                let kind = self.parse_if()?;
                vec![Stmt { kind, span: start.to(self.prev_span()) }]
            } else {
                self.expect_op(":")?;
                self.parse_block()?
            }
        } else {
            Vec::new()
        };
        Ok(StmtKind::If { cond, then, els })
    }

    /// `try/except` is not Iris. Report it once, keep the `try` body so later
    /// code still type-checks, and skip the handlers.
    fn parse_try(&mut self) -> PResult<StmtKind> {
        let sp = self.span();
        self.bump();
        self.diags.push(
            Diag::error("E0710", sp, "Iris has no exceptions: `try/except` is not supported")
                .help("fallible functions return `Result[T]`; handle it with `match r:` / `case Ok(v):` / `case Err(e):`, propagate with `value = f()?`, or default with `f().unwrap_or(x)`"),
        );
        self.expect_op(":")?;
        let body = self.parse_block()?;
        loop {
            if self.at_kw(Kw::Except) || self.at_kw(Kw::Finally) || self.at_kw(Kw::Else) {
                let is_finally = self.at_kw(Kw::Finally);
                self.bump();
                while !self.at_op(":") && !self.at_line_end() {
                    self.bump();
                }
                self.expect_op(":")?;
                let handler = self.parse_block()?;
                let _ = (is_finally, handler);
            } else {
                break;
            }
        }
        let cond = Expr { kind: ExprKind::Bool(true), span: sp };
        Ok(StmtKind::If { cond, then: body, els: Vec::new() })
    }

    fn parse_with(&mut self) -> PResult<StmtKind> {
        let sp = self.span();
        self.bump();
        self.diags.push(
            Diag::error("E0712", sp, "`with` blocks are not supported")
                .help("resources are released automatically; read and write whole files with `fs.read(path)?` and `fs.write(path, text)?`"),
        );
        let value = self.parse_expr()?;
        let mut stmts = Vec::new();
        if self.eat_kw(Kw::As) {
            let target = self.parse_bitor()?;
            let span = target.span.to(value.span);
            stmts.push(Stmt { kind: StmtKind::Assign { target, ty: None, value }, span });
        }
        self.expect_op(":")?;
        stmts.extend(self.parse_block()?);
        let cond = Expr { kind: ExprKind::Bool(true), span: sp };
        Ok(StmtKind::If { cond, then: stmts, els: Vec::new() })
    }

    fn parse_import(&mut self) -> PResult<StmtKind> {
        let start = self.span();
        if self.eat_kw(Kw::From) {
            let mut module = vec![self.expect_ident("a module name")?];
            while self.eat_op(".") {
                module.push(self.expect_ident("a module name")?);
            }
            if !self.eat_kw(Kw::Import) {
                return self.unexpected("`import`");
            }
            let mut names = Vec::new();
            let paren = self.eat_op("(");
            if self.at_op("*") {
                let sp = self.span();
                return self.fail(Diag::error("E0718", sp, "`import *` is not supported").help("import the names you use explicitly"));
            }
            loop {
                let name = self.expect_ident("a name to import")?;
                let alias = if self.eat_kw(Kw::As) { Some(self.expect_ident("an alias")?) } else { None };
                names.push((name, alias));
                if !self.eat_op(",") {
                    break;
                }
                if paren && self.at_op(")") {
                    break;
                }
            }
            if paren {
                self.expect_op(")")?;
            }
            self.expect_newline()?;
            Ok(StmtKind::Import(ImportDef { module, alias: None, names, is_from: true, span: start.to(self.prev_span()) }))
        } else {
            self.bump(); // import
            let mut module = vec![self.expect_ident("a module name")?];
            while self.eat_op(".") {
                module.push(self.expect_ident("a module name")?);
            }
            let alias = if self.eat_kw(Kw::As) { Some(self.expect_ident("an alias")?) } else { None };
            // `import a, b`: only the first is kept; the rest are parsed as separate imports by recursion.
            if self.eat_op(",") {
                let sp = self.prev_span();
                self.diags.push(Diag::error("E0101", sp, "write one `import` per line"));
                return Err(());
            }
            self.expect_newline()?;
            Ok(StmtKind::Import(ImportDef { module, alias, names: Vec::new(), is_from: false, span: start.to(self.prev_span()) }))
        }
    }

    fn parse_simple(&mut self) -> PResult<StmtKind> {
        // `x++` / `x--` (C/JS habit): the statement ends with two `+` or two `-`.
        let mut end = self.pos;
        while !matches!(self.toks[end].tok, Tok::Newline | Tok::Eof | Tok::Dedent) {
            end += 1;
        }
        if end >= self.pos + 3 {
            let (a, b) = (&self.toks[end - 2], &self.toks[end - 1]);
            let inc = matches!(a.tok, Tok::Op("+")) && matches!(b.tok, Tok::Op("+"));
            let dec = matches!(a.tok, Tok::Op("-")) && matches!(b.tok, Tok::Op("-"));
            if (inc || dec) && a.span.hi == b.span.lo {
                let sp = a.span.to(b.span);
                let target = self.parse_postfix()?;
                if self.pos == end - 2 {
                    let (sym, op) = if inc { ("+=", BinOp::Add) } else { ("-=", BinOp::Sub) };
                    self.diags.push(
                        Diag::error("E0708", sp, format!("`{}` is not an Iris operator", if inc { "++" } else { "--" })).fix(format!("use `{} 1`", sym), sp, format!(" {} 1", sym), true),
                    );
                    self.bump();
                    self.bump();
                    self.expect_newline()?;
                    let value = Expr { kind: ExprKind::Int(1), span: sp };
                    return Ok(StmtKind::AugAssign { target, op, value });
                }
                return self.unexpected("end of line");
            }
        }
        let target = self.parse_expr_list()?;
        if self.at_op(":") && matches!(target.kind, ExprKind::Name(_) | ExprKind::Attr(..)) {
            self.bump();
            let ty = self.parse_type()?;
            if self.eat_op("=") {
                let value = self.parse_expr_list()?;
                self.expect_newline()?;
                return Ok(StmtKind::Assign { target, ty: Some(ty), value });
            }
            let sp = target.span.to(ty.span);
            return self.fail(Diag::error("E0105", sp, "a variable declaration needs an initial value").help("write `name: T = value`"));
        }
        if self.eat_op("=") {
            let value = self.parse_expr_list()?;
            if self.at_op("=") {
                let sp = self.span();
                return self.fail(Diag::error("E0106", sp, "chained assignment (`a = b = c`) is not supported").help("assign each variable on its own line"));
            }
            self.expect_newline()?;
            return Ok(StmtKind::Assign { target, ty: None, value });
        }
        let aug = match self.peek() {
            Tok::Op("+=") => Some(BinOp::Add),
            Tok::Op("-=") => Some(BinOp::Sub),
            Tok::Op("*=") => Some(BinOp::Mul),
            Tok::Op("/=") => Some(BinOp::Div),
            Tok::Op("//=") => Some(BinOp::FloorDiv),
            Tok::Op("%=") => Some(BinOp::Mod),
            Tok::Op("**=") => Some(BinOp::Pow),
            Tok::Op("&=") => Some(BinOp::BitAnd),
            Tok::Op("|=") => Some(BinOp::BitOr),
            Tok::Op("^=") => Some(BinOp::BitXor),
            Tok::Op("<<=") => Some(BinOp::Shl),
            Tok::Op(">>=") => Some(BinOp::Shr),
            _ => None,
        };
        if let Some(op) = aug {
            self.bump();
            let value = self.parse_expr_list()?;
            self.expect_newline()?;
            return Ok(StmtKind::AugAssign { target, op, value });
        }
        self.expect_newline()?;
        Ok(StmtKind::Expr(target))
    }

    // ------------------------------------------------------------ definitions

    fn take_doc(body: &mut Vec<Stmt>) -> Option<String> {
        let is_doc = matches!(body.first(), Some(Stmt { kind: StmtKind::Expr(Expr { kind: ExprKind::Str(_), .. }), .. }));
        if is_doc {
            if let StmtKind::Expr(Expr { kind: ExprKind::Str(s), .. }) = body.remove(0).kind {
                return Some(dedent_doc(&s));
            }
        }
        None
    }

    fn parse_type_params(&mut self) -> PResult<Vec<Ident>> {
        let mut out = Vec::new();
        if self.eat_op("[") {
            while !self.at_op("]") {
                out.push(self.expect_ident("a type parameter name")?);
                if !self.eat_op(",") {
                    break;
                }
            }
            self.expect_op("]")?;
        }
        Ok(out)
    }

    fn parse_uses(&mut self) -> PResult<(Vec<Ident>, Span, bool)> {
        let insert_at = self.prev_span().end();
        if self.at_name("uses") && matches!(self.peek_n(1), Tok::Name(_)) {
            self.bump();
            let mut names = vec![self.expect_ident("an effect name")?];
            while self.eat_op(",") {
                names.push(self.expect_ident("an effect name")?);
            }
            let end = self.prev_span().end();
            Ok((names, end, true))
        } else {
            Ok((Vec::new(), insert_at, false))
        }
    }

    fn parse_def(&mut self, is_extern: bool) -> PResult<FuncDef> {
        let start = self.span();
        self.bump(); // def
        let mut name = self.expect_ident("a function name")?;
        // Prelude: `extern def math.sqrt(...)`
        while self.prelude && self.eat_op(".") {
            let part = self.expect_ident("a name")?;
            name = Ident { name: format!("{}.{}", name.name, part.name), span: name.span.to(part.span) };
        }
        let type_params = self.parse_type_params()?;
        self.expect_op("(")?;
        let params = self.parse_params()?;
        self.expect_op(")")?;
        let ret = if self.eat_op("->") { Some(self.parse_type()?) } else { None };
        let (uses, uses_span, has_uses) = self.parse_uses()?;
        // In the prelude a `def` without a body is implemented by the runtime.
        if is_extern || (self.prelude && !self.at_op(":")) {
            self.expect_newline()?;
            return Ok(FuncDef { name, type_params, params, ret, uses, uses_span, has_uses, doc: None, body: Vec::new(), span: start.to(self.prev_span()), is_extern: true });
        }
        self.expect_op(":")?;
        let mut body = self.parse_block()?;
        let doc = Self::take_doc(&mut body);
        Ok(FuncDef { name, type_params, params, ret, uses, uses_span, has_uses, doc, body, span: start.to(self.prev_span()), is_extern: false })
    }

    fn parse_params(&mut self) -> PResult<Vec<Param>> {
        let mut params = Vec::new();
        while !self.at_op(")") {
            if self.at_op("*") || self.at_op("**") {
                let sp = self.span();
                self.bump();
                if matches!(self.peek(), Tok::Name(_)) {
                    self.bump();
                    if self.eat_op(":") {
                        let _ = self.parse_type()?;
                    }
                    self.diags.push(
                        Diag::error("E0715", sp, "variadic parameters (`*args`, `**kwargs`) are not supported").help("take a `list[T]` or `dict[str, T]` parameter instead"),
                    );
                }
                if !self.eat_op(",") {
                    break;
                }
                continue;
            }
            if self.at_op("/") {
                self.bump();
                if !self.eat_op(",") {
                    break;
                }
                continue;
            }
            let is_mut = self.at_name("mut") && matches!(self.peek_n(1), Tok::Name(_));
            if is_mut {
                self.bump();
            }
            let name = self.expect_ident("a parameter name")?;
            let mut is_mut = is_mut;
            let ty = if self.eat_op(":") {
                if self.at_name("mut") && !matches!(self.peek_n(1), Tok::Op(",") | Tok::Op(")") | Tok::Op("=")) {
                    // `x: mut T` -> canonical is `mut x: T`
                    let m = self.span();
                    let next = self.toks[self.pos + 1].span;
                    self.diags.push(
                        Diag::error("E0716", m, "`mut` goes before the parameter name").fix_edits(
                            "move `mut`",
                            vec![Edit { span: Span::new(m.file, m.lo, next.lo), text: String::new() }, Edit { span: name.span.start(), text: "mut ".to_string() }],
                            true,
                        ),
                    );
                    self.bump();
                    is_mut = true;
                }
                Some(self.parse_type()?)
            } else {
                None
            };
            let default = if self.eat_op("=") { Some(self.parse_expr()?) } else { None };
            params.push(Param { name, ty, default, is_mut });
            if !self.eat_op(",") {
                break;
            }
        }
        Ok(params)
    }

    fn parse_class(&mut self, is_extern: bool) -> PResult<StmtKind> {
        let start = self.span();
        self.bump(); // class
        let name = self.expect_ident("a class name")?;
        let mut type_params = self.parse_type_params()?;
        let mut bases: Vec<Ident> = Vec::new();
        let mut bases_span = name.span.end();
        if self.at_op("(") {
            let lp = self.span();
            self.bump();
            let mut names: Vec<Ident> = Vec::new();
            let mut generic: Option<Vec<Ident>> = None;
            let mut depth = 0;
            while !(depth == 0 && self.at_op(")")) && !self.at_line_end() {
                match self.peek().clone() {
                    // `class Stack(Generic[T])`: the older Python spelling of type parameters.
                    Tok::Name(n) if depth == 0 && n == "Generic" && self.op_at(1, "[") => {
                        self.bump();
                        self.bump();
                        let mut params = Vec::new();
                        while let Tok::Name(p) = self.peek().clone() {
                            let span = self.bump().span;
                            params.push(Ident { name: p, span });
                            if !self.eat_op(",") {
                                break;
                            }
                        }
                        self.eat_op("]");
                        generic = Some(params);
                    }
                    // `metaclass=ABCMeta`
                    Tok::Name(_) if depth == 0 && self.op_at(1, "=") => {
                        self.bump();
                        self.bump();
                        if !self.at_op(")") && !self.at_line_end() {
                            self.bump();
                        }
                    }
                    Tok::Name(n) if depth == 0 => {
                        let mut base = Ident { name: n, span: self.bump().span };
                        // `shapes.Shape`: an interface of an imported module.
                        while self.at_op(".") && matches!(self.peek_n(1), Tok::Name(_)) {
                            self.bump();
                            let part = self.expect_ident("a name")?;
                            base = Ident { name: format!("{}.{}", base.name, part.name), span: base.span.to(part.span) };
                        }
                        names.push(base);
                    }
                    Tok::Op("[") | Tok::Op("(") => {
                        depth += 1;
                        self.bump();
                    }
                    Tok::Op("]") | Tok::Op(")") => {
                        depth -= 1;
                        self.bump();
                    }
                    _ => {
                        self.bump();
                    }
                }
            }
            let rp = self.expect_op(")")?;
            let sp = lp.to(rp);
            bases_span = sp;
            if let Some(params) = generic {
                let list = params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ");
                let mut d = Diag::error("E0725", sp, format!("type parameters are written after the class name: `class {}[{}]:`", name.name, list));
                if names.is_empty() {
                    let text = if type_params.is_empty() { format!("[{}]", list) } else { String::new() };
                    d = d.fix("declare the type parameters on the class", sp, text, true);
                } else {
                    d = d.help("there is no `Generic` base class: put the parameters in brackets after the name");
                }
                self.diags.push(d);
                if type_params.is_empty() {
                    type_params = params;
                }
            }
            let last = |b: &Ident| b.name.rsplit('.').next().unwrap_or("").to_string();
            if names.iter().any(|b| last(b) == "Protocol" || last(b) == "ABC") {
                // Python's two spellings of an interface: `class Shape(Protocol)` / `class Shape(ABC)`.
                let brackets = if type_params.is_empty() { String::new() } else { format!("[{}]", type_params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")) };
                self.diags.push(
                    Diag::error("E0728", sp, format!("an interface is declared with `interface {}:`, not with a `Protocol` or `ABC` base class", name.name))
                        .help("its body lists method signatures (`def area(self) -> float`); every class that defines those methods provides the interface")
                        .fix("declare an interface", start.to(rp), format!("interface {}{}", name.name, brackets), true),
                );
                self.expect_op(":")?;
                return self.parse_interface_body(start, name, type_params);
            }
            let is_plain = |b: &Ident| b.name == "object" || b.name == "BaseModel" || b.name == "NamedTuple" || b.name == "TypedDict";
            if names.iter().any(|b| b.name == "Enum" || b.name == "IntEnum" || b.name == "StrEnum") {
                self.diags.push(
                    Diag::error("E0721", sp, "enums are declared with `enum`, not `class X(Enum)`")
                        .help(format!("write `enum {}:` followed by one variant name per line (variants may carry data: `Circle(r: float)`)", name.name)),
                );
            } else if !names.is_empty() && names.iter().all(is_plain) {
                self.diags.push(Diag::error("E0722", sp, "Iris classes have no base classes").fix("remove the base list", sp, "", true));
            } else {
                // Anything else is decided by the checker (E0722).
                bases = names;
            }
        }
        self.expect_op(":")?;
        if !matches!(self.peek(), Tok::Newline) {
            // `class A: pass`
            let _ = self.parse_stmt();
            return Ok(StmtKind::ClassDef(Rc::new(ClassDef { name, type_params, bases, bases_span, fields: Vec::new(), methods: Vec::new(), doc: None, span: start.to(self.prev_span()), is_extern })));
        }
        self.bump();
        if !matches!(self.peek(), Tok::Indent) {
            let sp = self.prev_span();
            return self.fail(Diag::error("E0107", sp, "expected an indented class body"));
        }
        self.bump();
        let mut fields: Vec<FieldDef> = Vec::new();
        let mut methods: Vec<Rc<FuncDef>> = Vec::new();
        let mut doc = None;
        while !matches!(self.peek(), Tok::Dedent | Tok::Eof) {
            let before = self.pos;
            let r: PResult<()> = (|| {
                match self.peek().clone() {
                    Tok::Newline => {
                        self.bump();
                    }
                    Tok::Str(s) if doc.is_none() && fields.is_empty() && methods.is_empty() => {
                        self.bump();
                        self.expect_newline()?;
                        doc = Some(dedent_doc(&s));
                    }
                    Tok::Kw(Kw::Pass) => {
                        self.bump();
                        self.expect_newline()?;
                    }
                    Tok::Op("...") => {
                        self.bump();
                        self.expect_newline()?;
                    }
                    Tok::Op("@") => self.parse_decorator()?,
                    Tok::Kw(Kw::Async) => {
                        self.bump();
                    }
                    Tok::Kw(Kw::Def) => {
                        let def_start = self.span();
                        let m = self.parse_def(is_extern)?;
                        if m.name.name == "__init__" {
                            let derived = self.convert_init(&m, def_start);
                            if fields.is_empty() {
                                if let Some(d) = derived {
                                    fields = d;
                                }
                            }
                        } else {
                            methods.push(Rc::new(m));
                        }
                    }
                    Tok::Name(_) if self.op_at(1, ":") => {
                        let fname = self.expect_ident("a field name")?;
                        self.bump();
                        let ty = self.parse_type()?;
                        let default = if self.eat_op("=") { Some(self.parse_expr_list()?) } else { None };
                        self.expect_newline()?;
                        fields.push(FieldDef { name: fname, ty, default });
                    }
                    Tok::Name(n) if self.op_at(1, "=") => {
                        let sp = self.span();
                        return self.fail(
                            Diag::error("E0723", sp, format!("class field `{}` needs a type annotation", n)).help(format!("write `{}: T = value`", n)),
                        );
                    }
                    _ => {
                        return self.unexpected("a field (`name: T`) or a method (`def`)");
                    }
                }
                Ok(())
            })();
            if r.is_err() {
                self.recover_stmt(before);
            }
        }
        if matches!(self.peek(), Tok::Dedent) {
            self.bump();
        }
        Ok(StmtKind::ClassDef(Rc::new(ClassDef { name, type_params, bases, bases_span, fields, methods, doc, span: start.to(self.prev_span()), is_extern })))
    }

    /// `interface Shape:` followed by one method signature per line.
    fn parse_interface(&mut self) -> PResult<StmtKind> {
        let start = self.span();
        if !self.at_name("interface") {
            let sp = self.span();
            let word = self.snippet(sp);
            self.diags.push(Diag::error("E0705", sp, format!("interfaces are declared with `interface`, not `{}`", word)).fix("use `interface`", sp, "interface", true));
        }
        self.bump(); // interface
        let name = self.expect_ident("an interface name")?;
        let type_params = self.parse_type_params()?;
        if self.at_op("(") {
            // `interface Shape(Protocol):` — there is nothing to derive from.
            let lp = self.span();
            let mut depth = 0;
            while !self.at_line_end() {
                if self.at_op("(") {
                    depth += 1;
                } else if self.at_op(")") {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                self.bump();
            }
            let rp = self.expect_op(")")?;
            self.diags.push(Diag::error("E0727", lp.to(rp), "an interface has no base list").fix("remove it", lp.to(rp), "", true));
        }
        self.expect_op(":")?;
        self.parse_interface_body(start, name, type_params)
    }

    fn parse_interface_body(&mut self, start: Span, name: Ident, type_params: Vec<Ident>) -> PResult<StmtKind> {
        if !matches!(self.peek(), Tok::Newline) {
            // `interface Marker: pass`
            let _ = self.parse_stmt();
            return Ok(StmtKind::InterfaceDef(Rc::new(InterfaceDef { name, type_params, methods: Vec::new(), doc: None, span: start.to(self.prev_span()) })));
        }
        self.bump();
        if !matches!(self.peek(), Tok::Indent) {
            let sp = self.prev_span();
            return self.fail(Diag::error("E0107", sp, "expected an indented interface body").help("list the methods a class must provide, one signature per line: `def area(self) -> float`"));
        }
        self.bump();
        let mut methods: Vec<Rc<FuncDef>> = Vec::new();
        let mut doc = None;
        while !matches!(self.peek(), Tok::Dedent | Tok::Eof) {
            let before = self.pos;
            let r: PResult<()> = (|| {
                match self.peek().clone() {
                    Tok::Newline => {
                        self.bump();
                    }
                    Tok::Str(s) if doc.is_none() && methods.is_empty() => {
                        self.bump();
                        self.expect_newline()?;
                        doc = Some(dedent_doc(&s));
                    }
                    Tok::Kw(Kw::Pass) | Tok::Op("...") => {
                        self.bump();
                        self.expect_newline()?;
                    }
                    Tok::Op("@") => self.parse_decorator()?,
                    Tok::Kw(Kw::Async) => {
                        self.bump();
                    }
                    Tok::Kw(Kw::Def) => methods.push(Rc::new(self.parse_signature()?)),
                    Tok::Name(n) if self.op_at(1, ":") || self.op_at(1, "=") => {
                        let sp = self.span();
                        return self.fail(
                            Diag::error("E0727", sp, format!("an interface lists methods, not fields (`{}`)", n))
                                .help(format!("declare a method instead, `def {}(self) -> T`, and let each class return its own value", n)),
                        );
                    }
                    _ => return self.unexpected("a method signature (`def name(self) -> T`)"),
                }
                Ok(())
            })();
            if r.is_err() {
                self.recover_stmt(before);
            }
        }
        if matches!(self.peek(), Tok::Dedent) {
            self.bump();
        }
        Ok(StmtKind::InterfaceDef(Rc::new(InterfaceDef { name, type_params, methods, doc, span: start.to(self.prev_span()) })))
    }

    /// A method signature inside an interface: `def area(self, scale: float = 1.0) -> float uses fs`.
    /// Python's placeholder bodies (`: ...`, `: pass`, a docstring) are accepted and ignored.
    fn parse_signature(&mut self) -> PResult<FuncDef> {
        let start = self.span();
        self.bump(); // def
        let name = self.expect_ident("a method name")?;
        let type_params = self.parse_type_params()?;
        self.expect_op("(")?;
        let params = self.parse_params()?;
        self.expect_op(")")?;
        let ret = if self.eat_op("->") { Some(self.parse_type()?) } else { None };
        let (uses, uses_span, has_uses) = self.parse_uses()?;
        let mut doc = None;
        if self.at_op(":") {
            self.bump();
            let before = self.diags.len();
            let mut body = self.parse_block()?;
            doc = Self::take_doc(&mut body);
            // `raise NotImplementedError` is the usual body of an abstract method in Python.
            let reported: Vec<Diag> = self.diags.drain(before..).collect();
            let raises = reported.iter().any(|d| d.code == "E0711");
            self.diags.extend(reported.into_iter().filter(|d| d.code != "E0711"));
            let real: Vec<&Stmt> = body.iter().filter(|s| !matches!(&s.kind, StmtKind::Pass | StmtKind::Error | StmtKind::Expr(Expr { kind: ExprKind::Ellipsis, .. }))).collect();
            if raises || !real.is_empty() {
                let sp = match (real.first(), real.last()) {
                    (Some(a), Some(b)) => a.span.to(b.span),
                    _ => name.span,
                };
                self.diags.push(
                    Diag::error("E0727", sp, format!("interface method `{}` has a body", name.name))
                        .help("an interface only lists signatures (`def area(self) -> float`); the code goes in each class that provides the method"),
                );
            }
        } else {
            self.expect_newline()?;
        }
        Ok(FuncDef { name, type_params, params, ret, uses, uses_span, has_uses, doc, body: Vec::new(), span: start.to(self.prev_span()), is_extern: false })
    }

    /// Python-style `__init__` -> typed field declarations. Reports E0720 with
    /// an automatic rewrite when every statement is `self.x = <param|literal>`.
    fn convert_init(&mut self, init: &FuncDef, def_start: Span) -> Option<Vec<FieldDef>> {
        // Replace from `def` to the end of the last body line (not the blank lines after it).
        let mut end = init.body.last().map(|s| s.span.hi).unwrap_or(init.span.hi).min(self.src.len() as u32) as usize;
        let bytes = self.src.as_bytes();
        while end > def_start.lo as usize && bytes[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        let whole = Span::new(def_start.file, def_start.lo, end as u32);
        let mut by_param: Vec<(usize, FieldDef, String)> = Vec::new();
        let mut literals: Vec<(FieldDef, String)> = Vec::new();
        let mut ok = true;
        for st in &init.body {
            match &st.kind {
                StmtKind::Pass => {}
                StmtKind::Assign { target, ty, value } => {
                    let field = match &target.kind {
                        ExprKind::Attr(obj, f) if matches!(&obj.kind, ExprKind::Name(n) if n == "self") => f.clone(),
                        _ => {
                            ok = false;
                            continue;
                        }
                    };
                    let param = match &value.kind {
                        ExprKind::Name(n) => init.params.iter().position(|p| &p.name.name == n),
                        _ => None,
                    };
                    if let Some(pi) = param {
                        let p = &init.params[pi];
                        match p.ty.clone().or_else(|| ty.clone()) {
                            Some(t) => {
                                let mut text = format!("{}: {}", field.name, self.snippet(t.span));
                                if let Some(d) = &p.default {
                                    text.push_str(&format!(" = {}", self.snippet(d.span)));
                                }
                                by_param.push((pi, FieldDef { name: field, ty: t, default: p.default.clone() }, text));
                            }
                            None => ok = false,
                        }
                    } else {
                        let lit_ty = match (&value.kind, ty) {
                            (_, Some(t)) => Some((t.clone(), self.snippet(t.span))),
                            (ExprKind::Int(_), None) => Some((named_type("int", value.span), "int".to_string())),
                            (ExprKind::Float(_), None) => Some((named_type("float", value.span), "float".to_string())),
                            (ExprKind::Str(_), None) => Some((named_type("str", value.span), "str".to_string())),
                            (ExprKind::Bool(_), None) => Some((named_type("bool", value.span), "bool".to_string())),
                            _ => None,
                        };
                        match lit_ty {
                            Some((t, tsrc)) => {
                                let text = format!("{}: {} = {}", field.name, tsrc, self.snippet(value.span));
                                literals.push((FieldDef { name: field, ty: t, default: Some(value.clone()) }, text));
                            }
                            None => ok = false,
                        }
                    }
                }
                _ => ok = false,
            }
        }
        let help = "declare typed fields at class level (`x: float`); `ClassName(x, y)` and `ClassName(x=.., y=..)` are generated automatically";
        if ok && !(by_param.is_empty() && literals.is_empty()) {
            by_param.sort_by_key(|(pi, _, _)| *pi);
            // Indentation of the `def` line.
            let line_start = self.src[..def_start.lo as usize].rfind('\n').map(|n| n + 1).unwrap_or(0);
            let indent: String = self.src[line_start..def_start.lo as usize].chars().take_while(|c| c.is_whitespace()).collect();
            let lines: Vec<String> = by_param.iter().map(|(_, _, t)| t.clone()).chain(literals.iter().map(|(_, t)| t.clone())).collect();
            let replacement = lines.join(&format!("\n{}", indent));
            self.diags.push(
                Diag::error("E0720", init.name.span, "`__init__` is not used in Iris: classes declare typed fields and get a constructor automatically")
                    .help(help)
                    .fix("replace `__init__` with field declarations", whole, replacement, true),
            );
            let fields: Vec<FieldDef> = by_param.into_iter().map(|(_, f, _)| f).chain(literals.into_iter().map(|(f, _)| f)).collect();
            Some(fields)
        } else {
            self.diags.push(
                Diag::error("E0720", init.name.span, "`__init__` is not used in Iris: classes declare typed fields and get a constructor automatically").help(format!(
                    "{}; put extra construction logic in a plain function that returns the object",
                    help
                )),
            );
            None
        }
    }

    fn parse_enum(&mut self) -> PResult<StmtKind> {
        let start = self.span();
        self.bump(); // enum
        let name = self.expect_ident("an enum name")?;
        let type_params = self.parse_type_params()?;
        self.expect_op(":")?;
        if !matches!(self.peek(), Tok::Newline) {
            return self.unexpected("end of line");
        }
        self.bump();
        if !matches!(self.peek(), Tok::Indent) {
            let sp = self.prev_span();
            return self.fail(Diag::error("E0107", sp, "expected an indented enum body with one variant per line"));
        }
        self.bump();
        let mut variants = Vec::new();
        let mut methods = Vec::new();
        let mut doc = None;
        while !matches!(self.peek(), Tok::Dedent | Tok::Eof) {
            let before = self.pos;
            let r: PResult<()> = (|| {
                match self.peek().clone() {
                    Tok::Newline => {
                        self.bump();
                    }
                    Tok::Str(s) if doc.is_none() && variants.is_empty() => {
                        self.bump();
                        self.expect_newline()?;
                        doc = Some(dedent_doc(&s));
                    }
                    Tok::Kw(Kw::Pass) => {
                        self.bump();
                        self.expect_newline()?;
                    }
                    Tok::Kw(Kw::Def) => methods.push(Rc::new(self.parse_def(false)?)),
                    Tok::Name(_) => {
                        let vname = self.expect_ident("a variant name")?;
                        let mut fields = Vec::new();
                        if self.eat_op("(") {
                            let mut n = 0;
                            while !self.at_op(")") {
                                if matches!(self.peek(), Tok::Name(_)) && self.op_at(1, ":") {
                                    let fname = self.expect_ident("a field name")?;
                                    self.bump();
                                    let ty = self.parse_type()?;
                                    fields.push((fname, ty));
                                } else {
                                    let ty = self.parse_type()?;
                                    fields.push((Ident { name: format!("v{}", n), span: ty.span }, ty));
                                }
                                n += 1;
                                if !self.eat_op(",") {
                                    break;
                                }
                            }
                            self.expect_op(")")?;
                        }
                        if self.at_op("=") {
                            let sp = self.span();
                            self.bump();
                            let v = self.parse_expr()?;
                            self.diags.push(
                                Diag::error("E0724", sp.to(v.span), "enum variants do not have explicit values").fix("remove the value", Span::new(sp.file, self.toks[self.pos.saturating_sub(1)].span.lo.min(sp.lo), v.span.hi), "", false),
                            );
                        }
                        self.expect_newline()?;
                        variants.push(VariantDef { name: vname, fields });
                    }
                    _ => return self.unexpected("a variant name"),
                }
                Ok(())
            })();
            if r.is_err() {
                self.recover_stmt(before);
            }
        }
        if matches!(self.peek(), Tok::Dedent) {
            self.bump();
        }
        Ok(StmtKind::EnumDef(Rc::new(EnumDef { name, type_params, variants, methods, doc, span: start.to(self.prev_span()) })))
    }

    fn parse_goal(&mut self) -> PResult<StmtKind> {
        let start = self.span();
        self.bump(); // goal
        let name = self.expect_ident("a goal name")?;
        self.expect_op("(")?;
        let params = self.parse_params()?;
        self.expect_op(")")?;
        let ret = if self.eat_op("->") { Some(self.parse_type()?) } else { None };
        let (uses, uses_span, has_uses) = self.parse_uses()?;
        self.expect_op(":")?;
        if !matches!(self.peek(), Tok::Newline) {
            return self.unexpected("end of line");
        }
        self.bump();
        if !matches!(self.peek(), Tok::Indent) {
            let sp = self.prev_span();
            return self.fail(Diag::error("E0107", sp, "expected an indented goal body").help("a goal body holds a docstring, settings (`attempts = 5`) and `check` lines"));
        }
        self.bump();
        let mut doc = None;
        let mut settings = Vec::new();
        let mut checks = Vec::new();
        while !matches!(self.peek(), Tok::Dedent | Tok::Eof) {
            let before = self.pos;
            let r: PResult<()> = (|| {
                match self.peek().clone() {
                    Tok::Newline => {
                        self.bump();
                    }
                    Tok::Str(s) if doc.is_none() => {
                        self.bump();
                        self.expect_newline()?;
                        doc = Some(dedent_doc(&s));
                    }
                    Tok::Kw(Kw::Pass) => {
                        self.bump();
                        self.expect_newline()?;
                    }
                    Tok::Name(n) if n == "check" && !self.op_at(1, "=") => {
                        let cstart = self.span();
                        self.bump();
                        let expr = self.parse_expr()?;
                        let msg = if self.eat_op(",") { Some(self.parse_expr()?) } else { None };
                        self.expect_newline()?;
                        let src = self.snippet(expr.span);
                        checks.push(CheckDef { span: cstart.to(expr.span), expr, msg, src });
                    }
                    Tok::Kw(Kw::Assert) => {
                        let sp = self.span();
                        return self.fail(Diag::error("E0601", sp, "goal criteria are written with `check`, not `assert`").fix("use `check`", sp, "check", true));
                    }
                    Tok::Name(_) if self.op_at(1, "=") => {
                        let key = self.expect_ident("a setting name")?;
                        self.bump();
                        let value = self.parse_expr_list()?;
                        self.expect_newline()?;
                        settings.push((key, value));
                    }
                    _ => {
                        let sp = self.span();
                        return self.fail(
                            Diag::error("E0601", sp, "a goal body may only contain a docstring, settings (`name = value`) and `check <condition>` lines")
                                .help("put ordinary code in a function and call it from a `check`"),
                        );
                    }
                }
                Ok(())
            })();
            if r.is_err() {
                self.recover_stmt(before);
            }
        }
        let end = self.prev_span();
        if matches!(self.peek(), Tok::Dedent) {
            self.bump();
        }
        let span = start.to(end);
        let src = self.snippet(span).trim_end().to_string();
        Ok(StmtKind::GoalDef(Rc::new(GoalDef { name, params, ret, uses, uses_span, has_uses, doc, settings, checks, span, src })))
    }

    fn parse_test(&mut self) -> PResult<StmtKind> {
        let start = self.span();
        self.bump(); // test
        let name = match self.bump().tok {
            Tok::Str(s) => s,
            _ => String::new(),
        };
        self.expect_op(":")?;
        let body = self.parse_block()?;
        Ok(StmtKind::TestDef(Rc::new(TestDef { name, body, span: start.to(self.prev_span()) })))
    }

    fn parse_match(&mut self) -> PResult<StmtKind> {
        self.bump(); // match
        let subject = self.parse_expr_list()?;
        self.expect_op(":")?;
        self.bump(); // newline
        self.bump(); // indent
        let mut arms = Vec::new();
        while !matches!(self.peek(), Tok::Dedent | Tok::Eof) {
            if matches!(self.peek(), Tok::Newline) {
                self.bump();
                continue;
            }
            if !self.at_name("case") {
                let before = self.pos;
                let _: PResult<()> = self.unexpected("`case`");
                self.recover_stmt(before);
                continue;
            }
            let start = self.span();
            self.bump();
            let before = self.pos;
            let arm: PResult<MatchArm> = (|| {
                let pattern = self.parse_pattern_top()?;
                let guard = if self.eat_kw(Kw::If) { Some(self.parse_expr()?) } else { None };
                self.expect_op(":")?;
                let body = self.parse_block()?;
                Ok(MatchArm { pattern, guard, body, span: start.to(self.prev_span()) })
            })();
            match arm {
                Ok(a) => arms.push(a),
                Err(()) => self.recover_stmt(before),
            }
        }
        if matches!(self.peek(), Tok::Dedent) {
            self.bump();
        }
        Ok(StmtKind::Match { subject, arms })
    }

    // --------------------------------------------------------------- patterns

    fn parse_pattern_top(&mut self) -> PResult<Pattern> {
        let first = self.parse_pattern_or()?;
        if self.at_op(",") {
            let mut items = vec![first];
            while self.eat_op(",") {
                if self.at_op(":") || self.at_kw(Kw::If) {
                    break;
                }
                items.push(self.parse_pattern_or()?);
            }
            let span = items[0].span.to(items[items.len() - 1].span);
            return Ok(Pattern { kind: PatKind::Tuple(items), span });
        }
        Ok(first)
    }

    fn parse_pattern_or(&mut self) -> PResult<Pattern> {
        let first = self.parse_pattern_atom()?;
        if self.at_op("|") {
            let mut alts = vec![first];
            while self.eat_op("|") {
                alts.push(self.parse_pattern_atom()?);
            }
            let span = alts[0].span.to(alts[alts.len() - 1].span);
            return Ok(Pattern { kind: PatKind::Or(alts), span });
        }
        Ok(first)
    }

    fn parse_pattern_atom(&mut self) -> PResult<Pattern> {
        let start = self.span();
        match self.peek().clone() {
            Tok::Name(n) if n == "_" => {
                self.bump();
                Ok(Pattern { kind: PatKind::Wildcard, span: start })
            }
            Tok::Kw(Kw::None) => {
                self.bump();
                Ok(Pattern { kind: PatKind::None, span: start })
            }
            Tok::Kw(Kw::True) | Tok::Kw(Kw::False) | Tok::Int(_) | Tok::Float(_) | Tok::Str(_) => {
                let e = self.parse_atom()?;
                Ok(Pattern { span: e.span, kind: PatKind::Lit(e) })
            }
            Tok::Op("-") => {
                self.bump();
                let e = self.parse_atom()?;
                let span = start.to(e.span);
                let neg = Expr { kind: ExprKind::Unary(UnOp::Neg, Box::new(e)), span };
                Ok(Pattern { kind: PatKind::Lit(neg), span })
            }
            Tok::Op("(") => {
                self.bump();
                let mut items = Vec::new();
                let mut trailing_comma = false;
                while !self.at_op(")") {
                    items.push(self.parse_pattern_or()?);
                    trailing_comma = self.eat_op(",");
                    if !trailing_comma {
                        break;
                    }
                }
                let end = self.expect_op(")")?;
                if items.len() == 1 && !trailing_comma {
                    return Ok(items.pop().unwrap());
                }
                Ok(Pattern { kind: PatKind::Tuple(items), span: start.to(end) })
            }
            Tok::Op("[") => self.fail(Diag::error("E0109", start, "list patterns are not supported").help("match on `len(xs)` or index the list inside the arm")),
            Tok::Name(_) => {
                let mut path = vec![self.expect_ident("a pattern")?];
                while self.eat_op(".") {
                    path.push(self.expect_ident("a name")?);
                }
                if self.eat_op("(") {
                    let mut args = Vec::new();
                    while !self.at_op(")") {
                        if matches!(self.peek(), Tok::Name(_)) && self.op_at(1, "=") {
                            let key = self.expect_ident("a field name")?;
                            self.bump();
                            let p = self.parse_pattern_or()?;
                            args.push((Some(key), p));
                        } else {
                            args.push((None, self.parse_pattern_or()?));
                        }
                        if !self.eat_op(",") {
                            break;
                        }
                    }
                    let end = self.expect_op(")")?;
                    return Ok(Pattern { kind: PatKind::Ctor { path, args, has_parens: true }, span: start.to(end) });
                }
                if path.len() == 1 {
                    let id = path.pop().unwrap();
                    return Ok(Pattern { span: id.span, kind: PatKind::Name(id) });
                }
                let span = start.to(self.prev_span());
                Ok(Pattern { kind: PatKind::Ctor { path, args: Vec::new(), has_parens: false }, span })
            }
            _ => self.unexpected("a pattern"),
        }
    }

    // ------------------------------------------------------------------ types

    pub fn parse_type(&mut self) -> PResult<TypeExpr> {
        let mut t = self.parse_type_atom()?;
        loop {
            if self.at_op("?") {
                let end = self.bump().span;
                let span = t.span.to(end);
                t = TypeExpr { kind: TypeKind::Optional(Box::new(t)), span };
            } else if self.at_op("|") {
                let bar = self.bump().span;
                let rhs = self.parse_type_atom()?;
                let span = t.span.to(rhs.span);
                if matches!(rhs.kind, TypeKind::None) {
                    t = TypeExpr { kind: TypeKind::Optional(Box::new(t)), span };
                } else if matches!(t.kind, TypeKind::None) {
                    t = TypeExpr { kind: TypeKind::Optional(Box::new(rhs)), span };
                } else {
                    self.diags.push(
                        Diag::error("E0310", bar, "union types are not supported (only `T | None`, written `T?`)")
                            .help("declare an `enum` with one variant per alternative"),
                    );
                }
            } else {
                break;
            }
        }
        Ok(t)
    }

    fn parse_type_atom(&mut self) -> PResult<TypeExpr> {
        let start = self.span();
        match self.peek().clone() {
            Tok::Kw(Kw::None) => {
                self.bump();
                Ok(TypeExpr { kind: TypeKind::None, span: start })
            }
            Tok::Str(s) => {
                // Python forward reference: "Point"
                self.bump();
                Ok(TypeExpr { kind: TypeKind::Name(s.trim().to_string(), Vec::new()), span: start })
            }
            Tok::Op("(") => {
                self.bump();
                let mut items = Vec::new();
                let mut trailing = false;
                while !self.at_op(")") {
                    items.push(self.parse_type()?);
                    trailing = self.eat_op(",");
                    if !trailing {
                        break;
                    }
                }
                let end = self.expect_op(")")?;
                if items.len() == 1 && !trailing {
                    return Ok(items.pop().unwrap());
                }
                Ok(TypeExpr { kind: TypeKind::Tuple(items), span: start.to(end) })
            }
            Tok::Op("[") => {
                // Parameter list inside Callable[[A, B], R]
                self.bump();
                let mut items = Vec::new();
                while !self.at_op("]") {
                    items.push(self.parse_type()?);
                    if !self.eat_op(",") {
                        break;
                    }
                }
                let end = self.expect_op("]")?;
                Ok(TypeExpr { kind: TypeKind::Tuple(items), span: start.to(end) })
            }
            Tok::Name(n) if n == "fn" && self.op_at(1, "(") => {
                self.bump();
                self.bump();
                let mut params = Vec::new();
                while !self.at_op(")") {
                    // allow `name: T` in fn types
                    if matches!(self.peek(), Tok::Name(_)) && self.op_at(1, ":") {
                        self.bump();
                        self.bump();
                    }
                    params.push(self.parse_type()?);
                    if !self.eat_op(",") {
                        break;
                    }
                }
                let mut end = self.expect_op(")")?;
                let ret = if self.eat_op("->") {
                    let r = self.parse_type()?;
                    end = r.span;
                    r
                } else {
                    TypeExpr { kind: TypeKind::None, span: end }
                };
                Ok(TypeExpr { kind: TypeKind::Fn(params, Box::new(ret)), span: start.to(end) })
            }
            Tok::Name(_) => {
                let mut name = self.expect_ident("a type")?.name;
                while self.at_op(".") && matches!(self.peek_n(1), Tok::Name(_)) {
                    self.bump();
                    name = format!("{}.{}", name, self.expect_ident("a type name")?.name);
                }
                let mut args = Vec::new();
                if self.eat_op("[") {
                    while !self.at_op("]") {
                        args.push(self.parse_type()?);
                        if !self.eat_op(",") {
                            break;
                        }
                    }
                    self.expect_op("]")?;
                }
                Ok(TypeExpr { kind: TypeKind::Name(name, args), span: start.to(self.prev_span()) })
            }
            _ => self.unexpected("a type"),
        }
    }

    // ------------------------------------------------------------ expressions

    /// `a, b, c` -> tuple; a single expression otherwise.
    pub fn parse_expr_list(&mut self) -> PResult<Expr> {
        let first = self.parse_expr()?;
        if self.at_op(",") {
            let mut items = vec![first];
            while self.eat_op(",") {
                if self.at_line_end() || self.at_op("=") || self.at_op(":") || self.at_op(")") {
                    break;
                }
                items.push(self.parse_expr()?);
            }
            let span = items[0].span.to(self.prev_span());
            return Ok(Expr { kind: ExprKind::Tuple(items), span });
        }
        Ok(first)
    }

    /// Assignment/loop targets: `x`, `a, b`, `(a, b)`, `obj.f`, `xs[i]`. Never consumes `in`.
    fn parse_target_list(&mut self) -> PResult<Expr> {
        let first = self.parse_bitor()?;
        if self.at_op(",") {
            let mut items = vec![first];
            while self.eat_op(",") {
                if self.at_kw(Kw::In) {
                    break;
                }
                items.push(self.parse_bitor()?);
            }
            let span = items[0].span.to(self.prev_span());
            return Ok(Expr { kind: ExprKind::Tuple(items), span });
        }
        Ok(first)
    }

    pub fn parse_expr(&mut self) -> PResult<Expr> {
        if self.at_kw(Kw::Lambda) {
            return self.parse_lambda();
        }
        let e = self.parse_or()?;
        if self.at_kw(Kw::If) {
            self.bump();
            let cond = self.parse_or()?;
            if !self.eat_kw(Kw::Else) {
                let sp = self.span();
                return self.fail(Diag::error("E0101", sp, "a conditional expression needs an `else` branch: `a if cond else b`"));
            }
            let els = self.parse_expr()?;
            let span = e.span.to(els.span);
            return Ok(Expr { kind: ExprKind::IfExp { cond: Box::new(cond), then: Box::new(e), els: Box::new(els) }, span });
        }
        if self.at_op(":=") {
            let sp = self.span();
            return self.fail(Diag::error("E0719", sp, "the walrus operator `:=` is not supported").help("assign on a separate line first"));
        }
        Ok(e)
    }

    fn parse_lambda(&mut self) -> PResult<Expr> {
        let start = self.span();
        self.bump();
        let mut params = Vec::new();
        while !self.at_op(":") {
            params.push(self.expect_ident("a parameter name")?);
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(":")?;
        let body = self.parse_expr()?;
        let span = start.to(body.span);
        Ok(Expr { kind: ExprKind::Lambda { params, body: Box::new(body) }, span })
    }

    fn parse_or(&mut self) -> PResult<Expr> {
        let mut left = self.parse_and()?;
        while self.eat_kw(Kw::Or) {
            let right = self.parse_and()?;
            let span = left.span.to(right.span);
            left = Expr { kind: ExprKind::Or(Box::new(left), Box::new(right)), span };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> PResult<Expr> {
        let mut left = self.parse_not()?;
        while self.eat_kw(Kw::And) {
            let right = self.parse_not()?;
            let span = left.span.to(right.span);
            left = Expr { kind: ExprKind::And(Box::new(left), Box::new(right)), span };
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> PResult<Expr> {
        if self.at_kw(Kw::Not) {
            let start = self.bump().span;
            let operand = self.parse_not()?;
            let span = start.to(operand.span);
            return Ok(Expr { kind: ExprKind::Not(Box::new(operand)), span });
        }
        self.parse_cmp()
    }

    fn parse_cmp(&mut self) -> PResult<Expr> {
        let left = self.parse_bitor()?;
        let mut ops: Vec<(CmpOp, Expr)> = Vec::new();
        loop {
            let op = match self.peek() {
                Tok::Op("==") => CmpOp::Eq,
                Tok::Op("!=") => CmpOp::Ne,
                Tok::Op("<") => CmpOp::Lt,
                Tok::Op("<=") => CmpOp::Le,
                Tok::Op(">") => CmpOp::Gt,
                Tok::Op(">=") => CmpOp::Ge,
                Tok::Kw(Kw::In) => CmpOp::In,
                Tok::Kw(Kw::Not) if matches!(self.peek_n(1), Tok::Kw(Kw::In)) => {
                    self.bump();
                    CmpOp::NotIn
                }
                Tok::Kw(Kw::Is) => {
                    if matches!(self.peek_n(1), Tok::Kw(Kw::Not)) {
                        self.bump();
                        CmpOp::IsNot
                    } else {
                        CmpOp::Is
                    }
                }
                _ => break,
            };
            self.bump();
            let right = self.parse_bitor()?;
            ops.push((op, right));
        }
        if ops.is_empty() {
            return Ok(left);
        }
        let span = left.span.to(ops[ops.len() - 1].1.span);
        Ok(Expr { kind: ExprKind::Compare(Box::new(left), ops), span })
    }

    fn binary_level(&mut self, ops: &[(&str, BinOp)], next: fn(&mut Self) -> PResult<Expr>) -> PResult<Expr> {
        let mut left = next(self)?;
        loop {
            let mut found = None;
            for (sym, op) in ops {
                if self.at_op(sym) {
                    found = Some(*op);
                    break;
                }
            }
            match found {
                Some(op) => {
                    self.bump();
                    let right = next(self)?;
                    let span = left.span.to(right.span);
                    left = Expr { kind: ExprKind::Binary(op, Box::new(left), Box::new(right)), span };
                }
                None => return Ok(left),
            }
        }
    }

    fn parse_bitor(&mut self) -> PResult<Expr> {
        self.binary_level(&[("|", BinOp::BitOr)], Self::parse_bitxor)
    }
    fn parse_bitxor(&mut self) -> PResult<Expr> {
        self.binary_level(&[("^", BinOp::BitXor)], Self::parse_bitand)
    }
    fn parse_bitand(&mut self) -> PResult<Expr> {
        self.binary_level(&[("&", BinOp::BitAnd)], Self::parse_shift)
    }
    fn parse_shift(&mut self) -> PResult<Expr> {
        self.binary_level(&[("<<", BinOp::Shl), (">>", BinOp::Shr)], Self::parse_arith)
    }
    fn parse_arith(&mut self) -> PResult<Expr> {
        self.binary_level(&[("+", BinOp::Add), ("-", BinOp::Sub)], Self::parse_term)
    }
    fn parse_term(&mut self) -> PResult<Expr> {
        self.binary_level(&[("*", BinOp::Mul), ("/", BinOp::Div), ("//", BinOp::FloorDiv), ("%", BinOp::Mod)], Self::parse_unary)
    }

    fn parse_unary(&mut self) -> PResult<Expr> {
        let op = match self.peek() {
            Tok::Op("-") => Some(UnOp::Neg),
            Tok::Op("+") => Some(UnOp::Pos),
            Tok::Op("~") => Some(UnOp::Invert),
            _ => None,
        };
        if let Some(op) = op {
            let start = self.bump().span;
            let operand = self.parse_unary()?;
            let span = start.to(operand.span);
            return Ok(Expr { kind: ExprKind::Unary(op, Box::new(operand)), span });
        }
        self.parse_power()
    }

    fn parse_power(&mut self) -> PResult<Expr> {
        let base = self.parse_prefix()?;
        if self.eat_op("**") {
            let exp = self.parse_unary()?;
            let span = base.span.to(exp.span);
            return Ok(Expr { kind: ExprKind::Binary(BinOp::Pow, Box::new(base), Box::new(exp)), span });
        }
        Ok(base)
    }

    fn parse_prefix(&mut self) -> PResult<Expr> {
        if self.at_kw(Kw::Await) {
            let start = self.bump().span;
            let operand = self.parse_prefix()?;
            let span = start.to(operand.span);
            return Ok(Expr { kind: ExprKind::Await(Box::new(operand)), span });
        }
        if self.at_kw(Kw::Spawn) {
            let start = self.bump().span;
            let operand = self.parse_prefix()?;
            let span = start.to(operand.span);
            return Ok(Expr { kind: ExprKind::Spawn(Box::new(operand)), span });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> PResult<Expr> {
        let mut e = self.parse_atom()?;
        loop {
            if self.at_op("(") {
                self.bump();
                let args = self.parse_call_args()?;
                let end = self.expect_op(")")?;
                let span = e.span.to(end);
                e = Expr { kind: ExprKind::Call { func: Box::new(e), args }, span };
            } else if self.at_op("[") {
                self.bump();
                e = self.parse_subscript(e)?;
            } else if self.at_op(".") {
                self.bump();
                let name = match self.peek().clone() {
                    Tok::Name(name) => {
                        let span = self.bump().span;
                        Ident { name, span }
                    }
                    Tok::Int(i) => {
                        // tuple field: `t.0`
                        let span = self.bump().span;
                        Ident { name: i.to_string(), span }
                    }
                    _ => return self.unexpected("an attribute name"),
                };
                let span = e.span.to(name.span);
                e = Expr { kind: ExprKind::Attr(Box::new(e), name), span };
            } else if self.at_op("?") {
                let end = self.bump().span;
                let span = e.span.to(end);
                e = Expr { kind: ExprKind::Try(Box::new(e)), span };
            } else {
                return Ok(e);
            }
        }
    }

    fn parse_call_args(&mut self) -> PResult<Vec<Arg>> {
        let mut args = Vec::new();
        while !self.at_op(")") {
            if self.at_op("*") || self.at_op("**") {
                let sp = self.span();
                self.bump();
                let _ = self.parse_expr()?;
                self.diags.push(Diag::error("E0715", sp, "argument unpacking (`*args`, `**kwargs`) is not supported").help("pass each argument explicitly"));
            } else if matches!(self.peek(), Tok::Name(_)) && self.op_at(1, "=") {
                let name = self.expect_ident("an argument name")?;
                self.bump();
                let value = self.parse_expr()?;
                args.push(Arg { name: Some(name), value });
            } else {
                let value = self.parse_expr()?;
                if self.at_kw(Kw::For) {
                    let clauses = self.parse_comp_clauses()?;
                    let span = value.span.to(self.prev_span());
                    args.push(Arg { name: None, value: Expr { kind: ExprKind::ListComp { elt: Box::new(value), clauses }, span } });
                } else {
                    args.push(Arg { name: None, value });
                }
            }
            if !self.eat_op(",") {
                break;
            }
        }
        Ok(args)
    }

    fn parse_subscript(&mut self, base: Expr) -> PResult<Expr> {
        let lower = if self.at_op(":") { None } else { Some(self.parse_expr()?) };
        if self.at_op(":") {
            self.bump();
            let upper = if self.at_op(":") || self.at_op("]") { None } else { Some(Box::new(self.parse_expr()?)) };
            let step = if self.eat_op(":") {
                if self.at_op("]") {
                    None
                } else {
                    Some(Box::new(self.parse_expr()?))
                }
            } else {
                None
            };
            let end = self.expect_op("]")?;
            let span = base.span.to(end);
            return Ok(Expr { kind: ExprKind::Slice(Box::new(base), lower.map(Box::new), upper, step), span });
        }
        let mut index = match lower {
            Some(e) => e,
            None => return self.unexpected("an index"),
        };
        if self.at_op(",") {
            let mut items = vec![index];
            while self.eat_op(",") {
                if self.at_op("]") {
                    break;
                }
                items.push(self.parse_expr()?);
            }
            let span = items[0].span.to(self.prev_span());
            index = Expr { kind: ExprKind::Tuple(items), span };
        }
        let end = self.expect_op("]")?;
        let span = base.span.to(end);
        Ok(Expr { kind: ExprKind::Index(Box::new(base), Box::new(index)), span })
    }

    fn parse_comp_clauses(&mut self) -> PResult<Vec<CompClause>> {
        let mut clauses = Vec::new();
        while self.eat_kw(Kw::For) {
            let target = self.parse_target_list()?;
            if !self.eat_kw(Kw::In) {
                return self.unexpected("`in`");
            }
            let iter = self.parse_or()?;
            let mut conds = Vec::new();
            while self.eat_kw(Kw::If) {
                conds.push(self.parse_or()?);
            }
            clauses.push(CompClause { target, iter, conds });
        }
        Ok(clauses)
    }

    fn fstring_parts(&mut self, pieces: Vec<FPiece>) -> Vec<FPart> {
        let mut parts = Vec::new();
        for piece in pieces {
            match piece {
                FPiece::Lit(s) => parts.push(FPart::Lit(s)),
                FPiece::Expr { src, offset, conv, spec } => {
                    let (toks, diags) = lex(&src, self.file, offset, true);
                    let mut sub = Parser { src: self.src, file: self.file, toks, pos: 0, diags, prelude: self.prelude };
                    let parsed = sub.parse_expr_list();
                    if parsed.is_ok() && !sub.at_eof() {
                        let _: PResult<()> = sub.unexpected("end of the f-string expression");
                    }
                    self.diags.append(&mut sub.diags);
                    let expr = parsed.unwrap_or(Expr { kind: ExprKind::Error, span: Span::new(self.file, offset, offset + src.len() as u32) });
                    parts.push(FPart::Expr { expr: Box::new(expr), conv, spec });
                }
            }
        }
        parts
    }

    fn parse_atom(&mut self) -> PResult<Expr> {
        let start = self.span();
        match self.peek().clone() {
            Tok::Int(v) => {
                self.bump();
                Ok(Expr { kind: ExprKind::Int(v), span: start })
            }
            Tok::Float(v) => {
                self.bump();
                Ok(Expr { kind: ExprKind::Float(v), span: start })
            }
            Tok::Str(_) | Tok::FStr(_) => {
                // Adjacent literals concatenate, as in Python.
                let mut parts: Vec<FPart> = Vec::new();
                let mut any_f = false;
                loop {
                    match self.peek().clone() {
                        Tok::Str(s) => {
                            self.bump();
                            parts.push(FPart::Lit(s));
                        }
                        Tok::FStr(pieces) => {
                            self.bump();
                            any_f = true;
                            let mut converted = self.fstring_parts(pieces);
                            parts.append(&mut converted);
                        }
                        _ => break,
                    }
                }
                let span = start.to(self.prev_span());
                if any_f {
                    Ok(Expr { kind: ExprKind::FStr(parts), span })
                } else {
                    let mut text = String::new();
                    for p in parts {
                        if let FPart::Lit(s) = p {
                            text.push_str(&s);
                        }
                    }
                    Ok(Expr { kind: ExprKind::Str(text), span })
                }
            }
            Tok::Kw(Kw::True) => {
                self.bump();
                Ok(Expr { kind: ExprKind::Bool(true), span: start })
            }
            Tok::Kw(Kw::False) => {
                self.bump();
                Ok(Expr { kind: ExprKind::Bool(false), span: start })
            }
            Tok::Kw(Kw::None) => {
                self.bump();
                Ok(Expr { kind: ExprKind::None, span: start })
            }
            Tok::Op("...") => {
                self.bump();
                Ok(Expr { kind: ExprKind::Ellipsis, span: start })
            }
            Tok::Name(n) => {
                self.bump();
                Ok(Expr { kind: ExprKind::Name(n), span: start })
            }
            Tok::Kw(Kw::Lambda) => self.parse_lambda(),
            Tok::Op("(") => {
                self.bump();
                if self.at_op(")") {
                    let end = self.bump().span;
                    return Ok(Expr { kind: ExprKind::Tuple(Vec::new()), span: start.to(end) });
                }
                let first = self.parse_expr()?;
                if self.at_kw(Kw::For) {
                    let clauses = self.parse_comp_clauses()?;
                    let end = self.expect_op(")")?;
                    return Ok(Expr { kind: ExprKind::ListComp { elt: Box::new(first), clauses }, span: start.to(end) });
                }
                if self.at_op(",") {
                    let mut items = vec![first];
                    while self.eat_op(",") {
                        if self.at_op(")") {
                            break;
                        }
                        items.push(self.parse_expr()?);
                    }
                    let end = self.expect_op(")")?;
                    return Ok(Expr { kind: ExprKind::Tuple(items), span: start.to(end) });
                }
                let end = self.expect_op(")")?;
                Ok(Expr { kind: first.kind, span: start.to(end) })
            }
            Tok::Op("[") => {
                self.bump();
                if self.at_op("]") {
                    let end = self.bump().span;
                    return Ok(Expr { kind: ExprKind::List(Vec::new()), span: start.to(end) });
                }
                let first = self.parse_expr()?;
                if self.at_kw(Kw::For) {
                    let clauses = self.parse_comp_clauses()?;
                    let end = self.expect_op("]")?;
                    return Ok(Expr { kind: ExprKind::ListComp { elt: Box::new(first), clauses }, span: start.to(end) });
                }
                let mut items = vec![first];
                while self.eat_op(",") {
                    if self.at_op("]") {
                        break;
                    }
                    items.push(self.parse_expr()?);
                }
                let end = self.expect_op("]")?;
                Ok(Expr { kind: ExprKind::List(items), span: start.to(end) })
            }
            Tok::Op("{") => {
                self.bump();
                if self.at_op("}") {
                    let end = self.bump().span;
                    return Ok(Expr { kind: ExprKind::Dict(Vec::new()), span: start.to(end) });
                }
                let first = self.parse_expr()?;
                if self.eat_op(":") {
                    let value = self.parse_expr()?;
                    if self.at_kw(Kw::For) {
                        let clauses = self.parse_comp_clauses()?;
                        let end = self.expect_op("}")?;
                        return Ok(Expr { kind: ExprKind::DictComp { key: Box::new(first), value: Box::new(value), clauses }, span: start.to(end) });
                    }
                    let mut pairs = vec![(first, value)];
                    while self.eat_op(",") {
                        if self.at_op("}") {
                            break;
                        }
                        let k = self.parse_expr()?;
                        self.expect_op(":")?;
                        let v = self.parse_expr()?;
                        pairs.push((k, v));
                    }
                    let end = self.expect_op("}")?;
                    return Ok(Expr { kind: ExprKind::Dict(pairs), span: start.to(end) });
                }
                if self.at_kw(Kw::For) {
                    let clauses = self.parse_comp_clauses()?;
                    let end = self.expect_op("}")?;
                    return Ok(Expr { kind: ExprKind::SetComp { elt: Box::new(first), clauses }, span: start.to(end) });
                }
                let mut items = vec![first];
                while self.eat_op(",") {
                    if self.at_op("}") {
                        break;
                    }
                    items.push(self.parse_expr()?);
                }
                let end = self.expect_op("}")?;
                Ok(Expr { kind: ExprKind::Set(items), span: start.to(end) })
            }
            _ => self.unexpected("an expression"),
        }
    }
}

fn named_type(name: &str, span: Span) -> TypeExpr {
    TypeExpr { kind: TypeKind::Name(name.to_string(), Vec::new()), span }
}

/// Strip common leading indentation from a docstring (like `inspect.cleandoc`).
pub fn dedent_doc(s: &str) -> String {
    let lines: Vec<&str> = s.lines().collect();
    if lines.is_empty() {
        return String::new();
    }
    let indent = lines.iter().skip(1).filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    let mut out: Vec<String> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if i == 0 {
            out.push(l.trim().to_string());
        } else if l.len() >= indent {
            out.push(l[indent..].trim_end().to_string());
        } else {
            out.push(l.trim().to_string());
        }
    }
    while out.last().map(|l| l.is_empty()).unwrap_or(false) {
        out.pop();
    }
    while out.first().map(|l| l.is_empty()).unwrap_or(false) {
        out.remove(0);
    }
    out.join("\n")
}
