//! Lexer: Python-style tokens with INDENT/DEDENT, f-strings split into pieces,
//! and on-the-spot recovery for common JavaScript/C spellings (`&&`, `||`, `!`,
//! `===`, `//` comments) so one `iris fix` round repairs them.

use crate::diag::{Diag, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kw {
    Def,
    Class,
    If,
    Elif,
    Else,
    For,
    While,
    In,
    Not,
    And,
    Or,
    Is,
    Return,
    Break,
    Continue,
    Pass,
    Import,
    From,
    As,
    Lambda,
    True,
    False,
    None,
    Assert,
    Del,
    Await,
    Spawn,
    Try,
    Except,
    Finally,
    Raise,
    With,
    Yield,
    Async,
    Global,
    Nonlocal,
}

pub fn keyword(s: &str) -> Option<Kw> {
    Some(match s {
        "def" => Kw::Def,
        "class" => Kw::Class,
        "if" => Kw::If,
        "elif" => Kw::Elif,
        "else" => Kw::Else,
        "for" => Kw::For,
        "while" => Kw::While,
        "in" => Kw::In,
        "not" => Kw::Not,
        "and" => Kw::And,
        "or" => Kw::Or,
        "is" => Kw::Is,
        "return" => Kw::Return,
        "break" => Kw::Break,
        "continue" => Kw::Continue,
        "pass" => Kw::Pass,
        "import" => Kw::Import,
        "from" => Kw::From,
        "as" => Kw::As,
        "lambda" => Kw::Lambda,
        "True" => Kw::True,
        "False" => Kw::False,
        "None" => Kw::None,
        "assert" => Kw::Assert,
        "del" => Kw::Del,
        "await" => Kw::Await,
        "spawn" => Kw::Spawn,
        "try" => Kw::Try,
        "except" => Kw::Except,
        "finally" => Kw::Finally,
        "raise" => Kw::Raise,
        "with" => Kw::With,
        "yield" => Kw::Yield,
        "async" => Kw::Async,
        "global" => Kw::Global,
        "nonlocal" => Kw::Nonlocal,
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum FPiece {
    Lit(String),
    /// `src` is the raw expression text; `offset` its absolute byte offset in the file.
    Expr { src: String, offset: u32, conv: Option<char>, spec: Option<String> },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Int(i64),
    Float(f64),
    Str(String),
    FStr(Vec<FPiece>),
    Name(String),
    Kw(Kw),
    Op(&'static str),
    Newline,
    Indent,
    Dedent,
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

const OPS3: &[&str] = &["**=", "//=", ">>=", "<<=", "...", "===", "!=="];
const OPS2: &[&str] = &[
    "**", "//", "==", "!=", "<=", ">=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "->", "<<", ">>", ":=", "&&", "||", "=>",
];
const OPS1: &[&str] = &[
    "(", ")", "[", "]", "{", "}", ",", ":", ".", ";", "=", "+", "-", "*", "/", "%", "<", ">", "&", "|", "^", "~", "?", "@", "!",
];

struct Lexer<'a> {
    src: &'a str,
    b: &'a [u8],
    file: u16,
    base: u32,
    i: usize,
    toks: Vec<Token>,
    diags: Vec<Diag>,
    depth: i32,
    indents: Vec<usize>,
    expr_mode: bool,
}

/// Tokenize `src`. `base` is added to every span offset (used when lexing an
/// f-string sub-expression). In `expr_mode`, newlines/indentation are ignored.
pub fn lex(src: &str, file: u16, base: u32, expr_mode: bool) -> (Vec<Token>, Vec<Diag>) {
    let mut lx = Lexer { src, b: src.as_bytes(), file, base, i: 0, toks: Vec::new(), diags: Vec::new(), depth: 0, indents: vec![0], expr_mode };
    lx.run();
    (lx.toks, lx.diags)
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

impl<'a> Lexer<'a> {
    fn span(&self, lo: usize, hi: usize) -> Span {
        Span::new(self.file, self.base + lo as u32, self.base + hi as u32)
    }

    fn push(&mut self, tok: Tok, lo: usize, hi: usize) {
        let span = self.span(lo, hi);
        self.toks.push(Token { tok, span });
    }

    fn peek_char(&self, at: usize) -> Option<char> {
        self.src.get(at..).and_then(|s| s.chars().next())
    }

    fn last_is_line_break(&self) -> bool {
        match self.toks.last() {
            None => true,
            Some(t) => matches!(t.tok, Tok::Newline | Tok::Indent | Tok::Dedent),
        }
    }

    fn run(&mut self) {
        let mut at_line_start = !self.expr_mode;
        loop {
            if at_line_start && self.depth == 0 {
                // Measure indentation; skip blank and comment-only lines.
                let line_start = self.i;
                let mut col = 0usize;
                while self.i < self.b.len() {
                    match self.b[self.i] {
                        b' ' => col += 1,
                        b'\t' => col += 4 - (col % 4),
                        b'\r' | 0x0c => {}
                        _ => break,
                    }
                    self.i += 1;
                }
                if self.i >= self.b.len() {
                    break;
                }
                let c = self.b[self.i];
                if c == b'\n' {
                    self.i += 1;
                    continue;
                }
                if c == b'#' {
                    self.skip_line();
                    continue;
                }
                if c == b'/' && self.b.get(self.i + 1) == Some(&b'/') {
                    // `// comment` at the start of a line: a JS/C-style comment.
                    let sp = self.span(self.i, self.i + 2);
                    self.diags.push(
                        Diag::error("E0703", sp, "`//` is floor division in Iris, not a comment")
                            .help("comments start with `#`")
                            .fix("use `#`", sp, "#", true),
                    );
                    self.skip_line();
                    continue;
                }
                let cur = *self.indents.last().unwrap();
                if col > cur {
                    self.indents.push(col);
                    self.push(Tok::Indent, line_start, self.i);
                } else if col < cur {
                    while col < *self.indents.last().unwrap() {
                        self.indents.pop();
                        self.push(Tok::Dedent, self.i, self.i);
                    }
                    if col != *self.indents.last().unwrap() {
                        let sp = self.span(line_start, self.i);
                        self.diags.push(
                            Diag::error("E0102", sp, "inconsistent indentation: this line does not match any enclosing block")
                                .help("indent with 4 spaces per block level"),
                        );
                    }
                }
                at_line_start = false;
            }

            // Skip horizontal whitespace.
            while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | 0x0c) {
                self.i += 1;
            }
            if self.i >= self.b.len() {
                break;
            }
            let start = self.i;
            let c = self.b[self.i];
            match c {
                b'\n' => {
                    self.i += 1;
                    if self.depth == 0 && !self.expr_mode {
                        if !self.last_is_line_break() {
                            self.push(Tok::Newline, start, start + 1);
                        }
                        at_line_start = true;
                    }
                }
                b'#' => self.skip_line(),
                b'\\' if self.b.get(self.i + 1) == Some(&b'\n') => self.i += 2,
                b'\\' if self.b.get(self.i + 1) == Some(&b'\r') && self.b.get(self.i + 2) == Some(&b'\n') => self.i += 3,
                b'0'..=b'9' => self.number(),
                b'.' if matches!(self.b.get(self.i + 1), Some(b'0'..=b'9')) => self.number(),
                b'"' | b'\'' => self.string(start, ""),
                _ => {
                    let ch = self.peek_char(self.i).unwrap_or('\0');
                    if is_ident_start(ch) {
                        self.ident();
                    } else {
                        self.operator(ch);
                    }
                }
            }
        }
        if !self.expr_mode {
            let end = self.b.len();
            if !self.last_is_line_break() {
                self.push(Tok::Newline, end, end);
            }
            while self.indents.len() > 1 {
                self.indents.pop();
                self.push(Tok::Dedent, end, end);
            }
        }
        let end = self.b.len();
        self.push(Tok::Eof, end, end);
    }

    fn skip_line(&mut self) {
        while self.i < self.b.len() && self.b[self.i] != b'\n' {
            self.i += 1;
        }
    }

    fn ident(&mut self) {
        let start = self.i;
        while let Some(ch) = self.peek_char(self.i) {
            if is_ident_continue(ch) {
                self.i += ch.len_utf8();
            } else {
                break;
            }
        }
        let word = &self.src[start..self.i];
        // String prefix? (r, f, b, u, rf, fr, br, rb — any case)
        if word.len() <= 2 && matches!(self.b.get(self.i), Some(b'"') | Some(b'\'')) {
            let lower = word.to_ascii_lowercase();
            if matches!(lower.as_str(), "r" | "f" | "b" | "u" | "rf" | "fr" | "br" | "rb") {
                self.string(start, &lower);
                return;
            }
        }
        match keyword(word) {
            Some(kw) => self.push(Tok::Kw(kw), start, self.i),
            None => self.push(Tok::Name(word.to_string()), start, self.i),
        }
    }

    fn operator(&mut self, ch: char) {
        let start = self.i;
        let rest = &self.src[start..];
        for op in OPS3.iter().chain(OPS2.iter()).chain(OPS1.iter()) {
            if rest.starts_with(op) {
                self.i += op.len();
                let sp = self.span(start, self.i);
                match *op {
                    "(" | "[" | "{" => {
                        self.depth += 1;
                        self.push(Tok::Op(op), start, self.i);
                    }
                    ")" | "]" | "}" => {
                        if self.depth > 0 {
                            self.depth -= 1;
                        }
                        self.push(Tok::Op(op), start, self.i);
                    }
                    ";" => {
                        // Statement separator, as in Python.
                        if self.depth == 0 && !self.expr_mode {
                            if !self.last_is_line_break() {
                                self.push(Tok::Newline, start, self.i);
                            }
                        } else {
                            self.push(Tok::Op(";"), start, self.i);
                        }
                    }
                    "===" => {
                        self.diags.push(Diag::error("E0701", sp, "`===` is not an Iris operator").fix("use `==`", sp, "==", true));
                        self.push(Tok::Op("=="), start, self.i);
                    }
                    "!==" => {
                        self.diags.push(Diag::error("E0701", sp, "`!==` is not an Iris operator").fix("use `!=`", sp, "!=", true));
                        self.push(Tok::Op("!="), start, self.i);
                    }
                    "&&" => {
                        self.diags.push(Diag::error("E0701", sp, "`&&` is not an Iris operator").fix("use `and`", sp, "and", true));
                        self.push(Tok::Kw(Kw::And), start, self.i);
                    }
                    "||" => {
                        self.diags.push(Diag::error("E0701", sp, "`||` is not an Iris operator").fix("use `or`", sp, "or", true));
                        self.push(Tok::Kw(Kw::Or), start, self.i);
                    }
                    "!" => {
                        self.diags.push(Diag::error("E0701", sp, "`!` is not an Iris operator").fix("use `not`", sp, "not ", true));
                        self.push(Tok::Kw(Kw::Not), start, self.i);
                    }
                    _ => self.push(Tok::Op(op), start, self.i),
                }
                return;
            }
        }
        self.i += ch.len_utf8();
        let sp = self.span(start, self.i);
        self.diags.push(Diag::error("E0100", sp, format!("unexpected character `{}`", ch)));
    }

    fn number(&mut self) {
        let start = self.i;
        let b = self.b;
        // Prefixed integer literals.
        if b[self.i] == b'0' && self.i + 1 < b.len() {
            let radix = match b[self.i + 1] {
                b'x' | b'X' => 16,
                b'b' | b'B' => 2,
                b'o' | b'O' => 8,
                _ => 0,
            };
            if radix != 0 {
                self.i += 2;
                let ds = self.i;
                while self.i < b.len() && (b[self.i].is_ascii_alphanumeric() || b[self.i] == b'_') {
                    self.i += 1;
                }
                let digits: String = self.src[ds..self.i].chars().filter(|c| *c != '_').collect();
                match i64::from_str_radix(&digits, radix) {
                    Ok(v) => self.push(Tok::Int(v), start, self.i),
                    Err(_) => {
                        let sp = self.span(start, self.i);
                        self.diags.push(Diag::error("E0103", sp, "invalid integer literal"));
                        self.push(Tok::Int(0), start, self.i);
                    }
                }
                return;
            }
        }
        let mut is_float = false;
        while self.i < b.len() && (b[self.i].is_ascii_digit() || b[self.i] == b'_') {
            self.i += 1;
        }
        if self.i < b.len() && b[self.i] == b'.' {
            let next = b.get(self.i + 1).copied();
            let next_is_digit = matches!(next, Some(b'0'..=b'9'));
            let next_is_ident = match self.peek_char(self.i + 1) {
                Some(c) => is_ident_start(c) || c == '.',
                None => false,
            };
            if next_is_digit || !next_is_ident {
                is_float = true;
                self.i += 1;
                while self.i < b.len() && (b[self.i].is_ascii_digit() || b[self.i] == b'_') {
                    self.i += 1;
                }
            }
        }
        if self.i < b.len() && (b[self.i] == b'e' || b[self.i] == b'E') {
            let mut j = self.i + 1;
            if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_digit() {
                is_float = true;
                self.i = j;
                while self.i < b.len() && b[self.i].is_ascii_digit() {
                    self.i += 1;
                }
            }
        }
        let text: String = self.src[start..self.i].chars().filter(|c| *c != '_').collect();
        if is_float {
            match text.parse::<f64>() {
                Ok(v) => self.push(Tok::Float(v), start, self.i),
                Err(_) => {
                    let sp = self.span(start, self.i);
                    self.diags.push(Diag::error("E0103", sp, "invalid number literal"));
                    self.push(Tok::Float(0.0), start, self.i);
                }
            }
        } else {
            match text.parse::<i64>() {
                Ok(v) => self.push(Tok::Int(v), start, self.i),
                Err(_) => {
                    let sp = self.span(start, self.i);
                    self.diags.push(
                        Diag::error("E0103", sp, "integer literal does not fit in 64 bits").help("Iris `int` is a 64-bit signed integer; use a `float` literal for larger magnitudes"),
                    );
                    self.push(Tok::Int(0), start, self.i);
                }
            }
        }
    }

    /// Process one escape sequence starting at the backslash at `self.i`;
    /// appends to `out` and advances.
    fn escape(&mut self, out: &mut String) {
        let b = self.b;
        self.i += 1; // backslash
        if self.i >= b.len() {
            out.push('\\');
            return;
        }
        let c = b[self.i];
        self.i += 1;
        match c {
            b'n' => out.push('\n'),
            b't' => out.push('\t'),
            b'r' => out.push('\r'),
            b'\\' => out.push('\\'),
            b'\'' => out.push('\''),
            b'"' => out.push('"'),
            b'0' => out.push('\0'),
            b'a' => out.push('\x07'),
            b'b' => out.push('\x08'),
            b'f' => out.push('\x0c'),
            b'v' => out.push('\x0b'),
            b'\n' => {}
            b'\r' => {
                if self.i < b.len() && b[self.i] == b'\n' {
                    self.i += 1;
                }
            }
            b'x' | b'u' | b'U' => {
                let n = match c {
                    b'x' => 2,
                    b'u' => 4,
                    _ => 8,
                };
                let hex = self.src.get(self.i..self.i + n).unwrap_or("");
                match u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) {
                    Some(ch) if hex.len() == n => {
                        out.push(ch);
                        self.i += n;
                    }
                    _ => {
                        let sp = self.span(self.i - 2, (self.i + n).min(b.len()));
                        self.diags.push(Diag::error("E0104", sp, "invalid escape sequence in string"));
                    }
                }
            }
            _ => {
                // Unknown escape: keep it verbatim, like Python.
                out.push('\\');
                self.i -= 1;
                if let Some(ch) = self.peek_char(self.i) {
                    out.push(ch);
                    self.i += ch.len_utf8();
                }
            }
        }
    }

    fn string(&mut self, start: usize, prefix: &str) {
        let b = self.b;
        let raw = prefix.contains('r');
        let fstr = prefix.contains('f');
        if prefix.contains('b') {
            let sp = self.span(start, self.i);
            self.diags.push(Diag::error("E0704", sp, "bytes literals are not supported").help("use a `str` literal").fix("remove the `b` prefix", sp, prefix.replace('b', ""), true));
        }
        let quote = b[self.i];
        let triple = self.i + 2 < b.len() && b[self.i + 1] == quote && b[self.i + 2] == quote;
        self.i += if triple { 3 } else { 1 };
        let mut lit = String::new();
        let mut pieces: Vec<FPiece> = Vec::new();
        loop {
            if self.i >= b.len() {
                let sp = self.span(start, self.i.min(start + 1));
                self.diags.push(Diag::error("E0104", sp, "unterminated string literal"));
                break;
            }
            let c = b[self.i];
            if c == quote {
                if triple {
                    if self.i + 2 < b.len() && b[self.i + 1] == quote && b[self.i + 2] == quote {
                        self.i += 3;
                        break;
                    }
                    lit.push(quote as char);
                    self.i += 1;
                    continue;
                }
                self.i += 1;
                break;
            }
            if c == b'\n' && !triple {
                let sp = self.span(start, self.i);
                self.diags.push(Diag::error("E0104", sp, "unterminated string literal").help("close the quote on the same line, or use triple quotes for multi-line text"));
                break;
            }
            if c == b'\\' && !raw {
                self.escape(&mut lit);
                continue;
            }
            if fstr && c == b'{' {
                if self.b.get(self.i + 1) == Some(&b'{') {
                    lit.push('{');
                    self.i += 2;
                    continue;
                }
                if !lit.is_empty() {
                    pieces.push(FPiece::Lit(std::mem::take(&mut lit)));
                }
                self.fstring_expr(&mut pieces, quote, triple);
                continue;
            }
            if fstr && c == b'}' {
                if self.b.get(self.i + 1) == Some(&b'}') {
                    lit.push('}');
                    self.i += 2;
                    continue;
                }
                let sp = self.span(self.i, self.i + 1);
                self.diags.push(Diag::error("E0104", sp, "single `}` in f-string").help("write `}}` for a literal brace").fix("escape the brace", sp, "}}", true));
                lit.push('}');
                self.i += 1;
                continue;
            }
            let ch = self.peek_char(self.i).unwrap_or('\u{FFFD}');
            lit.push(ch);
            self.i += ch.len_utf8().max(1);
        }
        if fstr {
            if !lit.is_empty() {
                pieces.push(FPiece::Lit(lit));
            }
            self.push(Tok::FStr(pieces), start, self.i);
        } else {
            self.push(Tok::Str(lit), start, self.i);
        }
    }

    /// Scan `{expr!conv:spec}` inside an f-string; `self.i` is at the `{`.
    fn fstring_expr(&mut self, pieces: &mut Vec<FPiece>, outer_quote: u8, outer_triple: bool) {
        let b = self.b;
        let open = self.i;
        self.i += 1;
        let expr_start = self.i;
        let mut depth = 0i32;
        let mut expr_end: Option<usize> = None;
        let mut conv: Option<char> = None;
        let mut spec: Option<String> = None;
        let mut closed = false;
        while self.i < b.len() {
            let c = b[self.i];
            match c {
                b'\'' | b'"' => {
                    // Nested string literal inside the expression.
                    if c == outer_quote && !outer_triple && depth == 0 && expr_end.is_none() {
                        // Same quote as the enclosing single-line f-string and not inside brackets:
                        // treat as the end of the f-string (unterminated expression).
                        break;
                    }
                    let q = c;
                    self.i += 1;
                    while self.i < b.len() && b[self.i] != q {
                        if b[self.i] == b'\\' {
                            self.i += 1;
                        }
                        if self.i < b.len() && b[self.i] == b'\n' && !outer_triple {
                            break;
                        }
                        self.i += 1;
                    }
                    self.i += 1;
                    continue;
                }
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' => depth -= 1,
                b'}' => {
                    if depth == 0 {
                        if expr_end.is_none() {
                            expr_end = Some(self.i);
                        }
                        self.i += 1;
                        closed = true;
                        break;
                    }
                    depth -= 1;
                }
                b'!' if depth == 0 && expr_end.is_none() && self.b.get(self.i + 1) != Some(&b'=') => {
                    expr_end = Some(self.i);
                    if let Some(&k) = self.b.get(self.i + 1) {
                        conv = Some(k as char);
                        self.i += 1;
                    }
                }
                b':' if depth == 0 && spec.is_none() => {
                    if expr_end.is_none() {
                        expr_end = Some(self.i);
                    }
                    // Format spec runs to the matching `}`.
                    let spec_start = self.i + 1;
                    let mut d = 0i32;
                    let mut j = spec_start;
                    while j < b.len() {
                        match b[j] {
                            b'{' => d += 1,
                            b'}' => {
                                if d == 0 {
                                    break;
                                }
                                d -= 1;
                            }
                            b'\n' if !outer_triple => break,
                            _ => {}
                        }
                        j += 1;
                    }
                    spec = Some(self.src[spec_start..j.min(b.len())].to_string());
                    self.i = j;
                    continue;
                }
                b'\n' if !outer_triple => break,
                _ => {}
            }
            self.i += 1;
        }
        if !closed {
            let sp = self.span(open, (open + 1).min(b.len()));
            self.diags.push(Diag::error("E0104", sp, "unterminated `{` in f-string").help("close the expression with `}`, or write `{{` for a literal brace"));
            return;
        }
        let end = expr_end.unwrap_or(self.i - 1);
        let mut text = &self.src[expr_start..end];
        // `{x=}` debugging form: prints "x=" followed by repr(x).
        let trimmed = text.trim_end();
        if trimmed.ends_with('=') && !trimmed.ends_with("==") && !trimmed.ends_with("!=") && !trimmed.ends_with("<=") && !trimmed.ends_with(">=") {
            pieces.push(FPiece::Lit(text.to_string()));
            text = &trimmed[..trimmed.len() - 1];
            if conv.is_none() && spec.is_none() {
                conv = Some('r');
            }
        }
        if text.trim().is_empty() {
            let sp = self.span(open, self.i);
            self.diags.push(Diag::error("E0104", sp, "empty expression in f-string").help("write `{{}}` for literal braces"));
            return;
        }
        pieces.push(FPiece::Expr { src: text.to_string(), offset: self.base + expr_start as u32, conv, spec });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<Tok> {
        lex(src, 0, 0, false).0.into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn indentation() {
        let t = kinds("if x:\n    y = 1\n    if z:\n        w\nq\n");
        let indents = t.iter().filter(|k| **k == Tok::Indent).count();
        let dedents = t.iter().filter(|k| **k == Tok::Dedent).count();
        assert_eq!(indents, 2);
        assert_eq!(dedents, 2);
    }

    #[test]
    fn fstring_pieces() {
        let t = kinds("f\"a{x + 1:>5}b{d['k']!r}{{}}\"\n");
        match &t[0] {
            Tok::FStr(p) => {
                assert_eq!(p.len(), 5);
                assert!(matches!(&p[1], FPiece::Expr { src, spec: Some(s), .. } if src == "x + 1" && s == ">5"));
                assert!(matches!(&p[3], FPiece::Expr { src, conv: Some('r'), .. } if src == "d['k']"));
            }
            other => panic!("expected fstring, got {:?}", other),
        }
    }

    #[test]
    fn numbers_and_ops() {
        let t = kinds("x = 1_000 + 0x1f - 2.5e3 // 3 ** 2\n");
        assert!(t.contains(&Tok::Int(1000)));
        assert!(t.contains(&Tok::Int(31)));
        assert!(t.contains(&Tok::Float(2500.0)));
        assert!(t.contains(&Tok::Op("//")));
        assert!(t.contains(&Tok::Op("**")));
    }
}
