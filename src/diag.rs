//! Diagnostics: spans, source files, and LLM-friendly error reports.
//!
//! Every diagnostic has a stable code, a one-sentence message, an optional
//! `help` line saying what to do, and zero or more machine-applicable fixes.
//! `iris check --json` emits these verbatim so a model can repair code
//! without guessing; `iris fix` applies the fixes marked `safe` by itself.

use crate::json::Json;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub struct Span {
    pub file: u16,
    pub lo: u32,
    pub hi: u32,
}

impl Span {
    pub fn new(file: u16, lo: u32, hi: u32) -> Span {
        Span { file, lo, hi }
    }
    pub fn to(self, other: Span) -> Span {
        Span { file: self.file, lo: self.lo.min(other.lo), hi: self.hi.max(other.hi) }
    }
    /// Zero-width span at the start.
    pub fn start(self) -> Span {
        Span { file: self.file, lo: self.lo, hi: self.lo }
    }
    /// Zero-width span at the end.
    pub fn end(self) -> Span {
        Span { file: self.file, lo: self.hi, hi: self.hi }
    }
}

#[derive(Clone, Debug)]
pub struct SourceFile {
    pub path: String,
    pub text: String,
    line_starts: Vec<u32>,
}

impl SourceFile {
    pub fn new(path: &str, text: &str) -> SourceFile {
        let mut line_starts = vec![0u32];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i as u32 + 1);
            }
        }
        SourceFile { path: path.to_string(), text: text.to_string(), line_starts }
    }

    /// 1-based (line, column) of a byte offset. Column counts characters.
    pub fn line_col(&self, offset: u32) -> (usize, usize) {
        let line = match self.line_starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let start = self.line_starts[line] as usize;
        let end = (offset as usize).min(self.text.len());
        let col = self.text.get(start..end).map(|s| s.chars().count()).unwrap_or(0) + 1;
        (line + 1, col)
    }

    /// Text of a 1-based line, without the trailing newline.
    pub fn line_text(&self, line: usize) -> &str {
        if line == 0 || line > self.line_starts.len() {
            return "";
        }
        let start = self.line_starts[line - 1] as usize;
        let end = if line < self.line_starts.len() { self.line_starts[line] as usize } else { self.text.len() };
        self.text[start..end].trim_end_matches(['\n', '\r'])
    }

    pub fn snippet(&self, span: Span) -> &str {
        self.text.get(span.lo as usize..span.hi as usize).unwrap_or("")
    }
}

#[derive(Clone, Debug, Default)]
pub struct Sources {
    pub files: Vec<SourceFile>,
}

impl Sources {
    pub fn add(&mut self, path: &str, text: &str) -> u16 {
        self.files.push(SourceFile::new(path, text));
        (self.files.len() - 1) as u16
    }
    pub fn file(&self, id: u16) -> Option<&SourceFile> {
        self.files.get(id as usize)
    }
    /// "path:line:col" for a span.
    pub fn locate(&self, span: Span) -> String {
        match self.file(span.file) {
            Some(f) => {
                let (l, c) = f.line_col(span.lo);
                format!("{}:{}:{}", f.path, l, c)
            }
            None => "<unknown>".to_string(),
        }
    }
    pub fn snippet(&self, span: Span) -> &str {
        self.file(span.file).map(|f| f.snippet(span)).unwrap_or("")
    }
}

#[derive(Clone, Debug)]
pub struct Edit {
    pub span: Span,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct Fix {
    pub title: String,
    pub edits: Vec<Edit>,
    /// `safe` fixes are purely mechanical and never change intended behaviour;
    /// `iris fix` applies them automatically.
    pub safe: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Debug)]
pub struct Diag {
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    pub help: Option<String>,
    pub fixes: Vec<Fix>,
}

impl Diag {
    pub fn error(code: &'static str, span: Span, message: impl Into<String>) -> Diag {
        Diag { code, severity: Severity::Error, message: message.into(), span, help: None, fixes: Vec::new() }
    }
    pub fn warning(code: &'static str, span: Span, message: impl Into<String>) -> Diag {
        Diag { code, severity: Severity::Warning, message: message.into(), span, help: None, fixes: Vec::new() }
    }
    pub fn help(mut self, help: impl Into<String>) -> Diag {
        self.help = Some(help.into());
        self
    }
    /// Attach a single-edit fix.
    pub fn fix(mut self, title: impl Into<String>, span: Span, text: impl Into<String>, safe: bool) -> Diag {
        self.fixes.push(Fix { title: title.into(), edits: vec![Edit { span, text: text.into() }], safe });
        self
    }
    pub fn fix_edits(mut self, title: impl Into<String>, edits: Vec<Edit>, safe: bool) -> Diag {
        self.fixes.push(Fix { title: title.into(), edits, safe });
        self
    }
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

pub fn has_errors(diags: &[Diag]) -> bool {
    diags.iter().any(|d| d.is_error())
}

/// Human-readable rendering with a source excerpt and caret underline.
pub fn render_human(d: &Diag, sources: &Sources) -> String {
    let mut out = String::new();
    let sev = if d.is_error() { "error" } else { "warning" };
    out.push_str(&format!("{}[{}]: {}\n", sev, d.code, d.message));
    if let Some(f) = sources.file(d.span.file) {
        let (line, col) = f.line_col(d.span.lo);
        let (end_line, end_col) = f.line_col(d.span.hi.max(d.span.lo));
        out.push_str(&format!("  --> {}:{}:{}\n", f.path, line, col));
        let text = f.line_text(line);
        let gutter = format!("{:>4} | ", line);
        out.push_str(&gutter);
        out.push_str(text);
        out.push('\n');
        let width = if end_line == line && end_col > col { end_col - col } else { 1 };
        let pad: String = text.chars().take(col - 1).map(|c| if c == '\t' { '\t' } else { ' ' }).collect();
        out.push_str(&format!("     | {}{}\n", pad, "^".repeat(width.max(1))));
    }
    if let Some(h) = &d.help {
        out.push_str(&format!("  help: {}\n", h));
    }
    for fx in &d.fixes {
        let kind = if fx.safe { "fix (auto)" } else { "fix (suggested)" };
        if fx.edits.len() == 1 {
            let e = &fx.edits[0];
            let old = sources.snippet(e.span);
            if old.is_empty() {
                out.push_str(&format!("  {}: {} -> insert `{}`\n", kind, fx.title, e.text));
            } else if e.text.is_empty() {
                out.push_str(&format!("  {}: {} -> remove `{}`\n", kind, fx.title, old));
            } else {
                out.push_str(&format!("  {}: {} -> replace `{}` with `{}`\n", kind, fx.title, old, e.text));
            }
        } else {
            out.push_str(&format!("  {}: {}\n", kind, fx.title));
        }
    }
    out
}

/// Machine-readable rendering. Stable shape; documented in docs/TOOLING.md.
pub fn to_json(d: &Diag, sources: &Sources) -> Json {
    let mut pairs: Vec<(&str, Json)> = vec![
        ("code", Json::str(d.code)),
        ("severity", Json::str(if d.is_error() { "error" } else { "warning" })),
        ("message", Json::str(d.message.clone())),
    ];
    if let Some(f) = sources.file(d.span.file) {
        let (line, col) = f.line_col(d.span.lo);
        let (end_line, end_col) = f.line_col(d.span.hi.max(d.span.lo));
        pairs.push(("file", Json::str(f.path.clone())));
        pairs.push(("line", Json::Int(line as i64)));
        pairs.push(("col", Json::Int(col as i64)));
        pairs.push(("end_line", Json::Int(end_line as i64)));
        pairs.push(("end_col", Json::Int(end_col as i64)));
        pairs.push(("source", Json::str(f.line_text(line))));
    }
    if let Some(h) = &d.help {
        pairs.push(("help", Json::str(h.clone())));
    }
    let fixes: Vec<Json> = d
        .fixes
        .iter()
        .map(|fx| {
            let edits: Vec<Json> = fx
                .edits
                .iter()
                .map(|e| {
                    let (l, c) = sources.file(e.span.file).map(|f| f.line_col(e.span.lo)).unwrap_or((0, 0));
                    let (el, ec) = sources.file(e.span.file).map(|f| f.line_col(e.span.hi)).unwrap_or((0, 0));
                    Json::obj(vec![
                        ("line", Json::Int(l as i64)),
                        ("col", Json::Int(c as i64)),
                        ("end_line", Json::Int(el as i64)),
                        ("end_col", Json::Int(ec as i64)),
                        ("old", Json::str(sources.snippet(e.span))),
                        ("new", Json::str(e.text.clone())),
                    ])
                })
                .collect();
            Json::obj(vec![("title", Json::str(fx.title.clone())), ("safe", Json::Bool(fx.safe)), ("edits", Json::Arr(edits))])
        })
        .collect();
    if !fixes.is_empty() {
        pairs.push(("fixes", Json::Arr(fixes)));
    }
    Json::obj(pairs)
}

/// Apply fixes for one file to its text. Returns (new text, number of fixes applied).
/// Overlapping edits are skipped (they are picked up on the next round).
pub fn apply_fixes(text: &str, diags: &[Diag], file: u16, only_safe: bool) -> (String, usize) {
    let mut chosen: Vec<&Fix> = Vec::new();
    for d in diags {
        // First applicable fix per diagnostic.
        if let Some(fx) = d.fixes.iter().find(|f| (f.safe || !only_safe) && f.edits.iter().all(|e| e.span.file == file)) {
            chosen.push(fx);
        }
    }
    let mut edits: Vec<(u32, u32, &str)> = Vec::new();
    let mut applied = 0;
    'fixes: for fx in chosen {
        for e in &fx.edits {
            for (lo, hi, t) in &edits {
                let overlap = e.span.lo < *hi && *lo < e.span.hi;
                let same_point = e.span.lo == *lo && e.span.hi == *hi;
                if overlap || (same_point && *t == e.text.as_str()) || (same_point && e.span.lo == e.span.hi) {
                    continue 'fixes;
                }
            }
        }
        for e in &fx.edits {
            edits.push((e.span.lo, e.span.hi, e.text.as_str()));
        }
        applied += 1;
    }
    edits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let mut out = text.to_string();
    for (lo, hi, t) in edits {
        let (lo, hi) = (lo as usize, hi as usize);
        if lo <= hi && hi <= out.len() && out.is_char_boundary(lo) && out.is_char_boundary(hi) {
            out.replace_range(lo..hi, t);
        }
    }
    (out, applied)
}

/// Edit distance, used for "did you mean" suggestions and goal distances.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Best "did you mean" candidate for `name` among `candidates`.
pub fn closest<'a>(name: &str, candidates: impl Iterator<Item = &'a str>) -> Option<String> {
    let lname = name.to_lowercase();
    let mut best: Option<(usize, String)> = None;
    for c in candidates {
        if c == name {
            continue;
        }
        let lc = c.to_lowercase();
        let d = if lc == lname { 0 } else { levenshtein(&lname, &lc) };
        let limit = (name.chars().count().max(c.chars().count()) / 3).max(1);
        if d <= limit && best.as_ref().map(|(bd, _)| d < *bd).unwrap_or(true) {
            best = Some((d, c.to_string()));
        }
    }
    best.map(|(_, c)| c)
}
