//! Minimal JSON: value type, strict parser, serializer, and a tolerant extractor
//! for pulling a JSON value out of free-form LLM output. No dependencies.

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<Json>),
    /// Insertion-ordered object.
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn str(s: impl Into<String>) -> Json {
        Json::Str(s.into())
    }

    pub fn obj(pairs: Vec<(&str, Json)>) -> Json {
        Json::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub fn arr_of_strs(items: &[String]) -> Json {
        Json::Arr(items.iter().map(|s| Json::Str(s.clone())).collect())
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Path lookup: `j.path(&["a", "b"])`.
    pub fn path(&self, keys: &[&str]) -> Option<&Json> {
        let mut cur = self;
        for k in keys {
            cur = cur.get(k)?;
        }
        Some(cur)
    }

    pub fn idx(&self, i: usize) -> Option<&Json> {
        match self {
            Json::Arr(items) => items.get(i),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(i) => Some(*i),
            Json::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Some(*f as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Int(i) => Some(*i as f64),
            Json::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_obj(&self) -> Option<&Vec<(String, Json)>> {
        match self {
            Json::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    pub fn set(&mut self, key: &str, value: Json) {
        if let Json::Obj(pairs) = self {
            if let Some(slot) = pairs.iter_mut().find(|(k, _)| k == key) {
                slot.1 = value;
            } else {
                pairs.push((key.to_string(), value));
            }
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Json::Null => "null",
            Json::Bool(_) => "boolean",
            Json::Int(_) => "integer",
            Json::Float(_) => "number",
            Json::Str(_) => "string",
            Json::Arr(_) => "array",
            Json::Obj(_) => "object",
        }
    }

    pub fn parse(text: &str) -> Result<Json, String> {
        let mut p = Parser { s: text.as_bytes(), i: 0, depth: 0 };
        p.ws();
        let v = p.value()?;
        p.ws();
        if p.i != p.s.len() {
            return Err(format!("unexpected trailing characters at byte {}", p.i));
        }
        Ok(v)
    }

    /// Compact serialization.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, None, 0);
        out
    }

    /// Pretty serialization with 2-space indentation.
    pub fn pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, Some(2), 0);
        out
    }

    fn write(&self, out: &mut String, indent: Option<usize>, level: usize) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(i) => out.push_str(&i.to_string()),
            Json::Float(f) => {
                if f.is_finite() {
                    if f.fract() == 0.0 && f.abs() < 1.0e15 {
                        out.push_str(&format!("{:.1}", f));
                    } else {
                        out.push_str(&format!("{}", f));
                    }
                } else {
                    out.push_str("null");
                }
            }
            Json::Str(s) => write_str(out, s),
            Json::Arr(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                for (n, item) in items.iter().enumerate() {
                    if n > 0 {
                        out.push(',');
                    }
                    newline(out, indent, level + 1);
                    item.write(out, indent, level + 1);
                }
                newline(out, indent, level);
                out.push(']');
            }
            Json::Obj(pairs) => {
                if pairs.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                for (n, (k, v)) in pairs.iter().enumerate() {
                    if n > 0 {
                        out.push(',');
                    }
                    newline(out, indent, level + 1);
                    write_str(out, k);
                    out.push(':');
                    if indent.is_some() {
                        out.push(' ');
                    }
                    v.write(out, indent, level + 1);
                }
                newline(out, indent, level);
                out.push('}');
            }
        }
    }
}

fn newline(out: &mut String, indent: Option<usize>, level: usize) {
    if let Some(n) = indent {
        out.push('\n');
        for _ in 0..(n * level) {
            out.push(' ');
        }
    }
}

pub fn write_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Quote a string as a JSON string literal.
pub fn quote(s: &str) -> String {
    let mut out = String::new();
    write_str(&mut out, s);
    out
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    depth: u32,
}

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn err<T>(&self, msg: &str) -> Result<T, String> {
        Err(format!("invalid JSON at byte {}: {}", self.i, msg))
    }

    fn value(&mut self) -> Result<Json, String> {
        if self.i >= self.s.len() {
            return self.err("unexpected end of input");
        }
        self.depth += 1;
        if self.depth > 256 {
            return self.err("nesting too deep");
        }
        let v = match self.s[self.i] {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string().map(Json::Str),
            b't' => self.lit("true", Json::Bool(true)),
            b'f' => self.lit("false", Json::Bool(false)),
            b'n' => self.lit("null", Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            c => self.err(&format!("unexpected character '{}'", c as char)),
        };
        self.depth -= 1;
        v
    }

    fn lit(&mut self, word: &str, v: Json) -> Result<Json, String> {
        if self.s[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Ok(v)
        } else {
            self.err("invalid literal")
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.i;
        let mut is_float = false;
        if self.s[self.i] == b'-' {
            self.i += 1;
        }
        while self.i < self.s.len() {
            match self.s[self.i] {
                b'0'..=b'9' => self.i += 1,
                b'.' | b'e' | b'E' | b'+' | b'-' => {
                    is_float = true;
                    self.i += 1;
                }
                _ => break,
            }
        }
        let text = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("");
        if !is_float {
            if let Ok(i) = text.parse::<i64>() {
                return Ok(Json::Int(i));
            }
        }
        match text.parse::<f64>() {
            Ok(f) => Ok(Json::Float(f)),
            Err(_) => self.err("invalid number"),
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        if self.i + 4 > self.s.len() {
            return self.err("truncated \\u escape");
        }
        let text = std::str::from_utf8(&self.s[self.i..self.i + 4]).unwrap_or("");
        match u32::from_str_radix(text, 16) {
            Ok(v) => {
                self.i += 4;
                Ok(v)
            }
            Err(_) => self.err("invalid \\u escape"),
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.i += 1; // opening quote
        let mut out: Vec<u8> = Vec::new();
        loop {
            if self.i >= self.s.len() {
                return self.err("unterminated string");
            }
            let c = self.s[self.i];
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    if self.i >= self.s.len() {
                        return self.err("unterminated escape");
                    }
                    let e = self.s[self.i];
                    self.i += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let mut cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp) {
                                // surrogate pair
                                if self.s[self.i..].starts_with(b"\\u") {
                                    self.i += 2;
                                    let lo = self.hex4()?;
                                    if (0xDC00..0xE000).contains(&lo) {
                                        cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                    } else {
                                        cp = 0xFFFD;
                                    }
                                } else {
                                    cp = 0xFFFD;
                                }
                            }
                            let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return self.err("invalid escape"),
                    }
                }
                c => out.push(c),
            }
        }
        match String::from_utf8(out) {
            Ok(s) => Ok(s),
            Err(_) => self.err("invalid UTF-8 in string"),
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.i < self.s.len() && self.s[self.i] == b']' {
            self.i += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.ws();
            items.push(self.value()?);
            self.ws();
            if self.i >= self.s.len() {
                return self.err("unterminated array");
            }
            match self.s[self.i] {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return self.err("expected ',' or ']'"),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.i += 1;
        let mut pairs: Vec<(String, Json)> = Vec::new();
        self.ws();
        if self.i < self.s.len() && self.s[self.i] == b'}' {
            self.i += 1;
            return Ok(Json::Obj(pairs));
        }
        loop {
            self.ws();
            if self.i >= self.s.len() || self.s[self.i] != b'"' {
                return self.err("expected string key");
            }
            let key = self.string()?;
            self.ws();
            if self.i >= self.s.len() || self.s[self.i] != b':' {
                return self.err("expected ':'");
            }
            self.i += 1;
            self.ws();
            let v = self.value()?;
            pairs.push((key, v));
            self.ws();
            if self.i >= self.s.len() {
                return self.err("unterminated object");
            }
            match self.s[self.i] {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Ok(Json::Obj(pairs));
                }
                _ => return self.err("expected ',' or '}'"),
            }
        }
    }
}

/// Find the end (exclusive) of the balanced JSON value starting at `start`
/// (which must be `{` or `[`), respecting strings and escapes.
fn balanced_end(b: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    let mut i = start;
    while i < b.len() {
        let c = b[i];
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
            }
        } else {
            match c {
                b'"' => in_str = true,
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// Extract the first JSON object/array embedded in free-form text (e.g. an LLM
/// reply that wraps JSON in prose or code fences). Falls back to parsing the
/// whole trimmed text as a scalar.
pub fn extract_json(text: &str) -> Option<Json> {
    let trimmed = text.trim();
    if let Ok(v) = Json::parse(trimmed) {
        return Some(v);
    }
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' || b[i] == b'[' {
            if let Some(end) = balanced_end(b, i) {
                if let Ok(v) = Json::parse(&text[i..end]) {
                    return Some(v);
                }
            }
        }
        i += 1;
    }
    None
}

/// Turn almost-JSON into JSON: single-quoted strings, Python and JavaScript literals
/// (`True`, `None`, `undefined`), trailing commas, unquoted keys, `//` comments, curly
/// quotes, raw line breaks inside strings. `None` when nothing needed repair.
///
/// Only for text written by a model. A slip in the envelope of a reply should not cost
/// another model call — the same policy as the compiler's mechanical fixes for code. The
/// content is untouched: it is still decoded by type and measured by the goal's checks.
pub fn repair_json(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 8);
    let mut changed = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' | '\u{201c}' | '\u{201d}' => {
                let curly = c != '"';
                changed |= curly;
                out.push('"');
                i += 1;
                while i < chars.len() {
                    let d = chars[i];
                    if d == '\\' {
                        out.push(d);
                        if i + 1 < chars.len() {
                            out.push(chars[i + 1]);
                        }
                        i += 2;
                        continue;
                    }
                    if d == '"' || (curly && (d == '\u{201c}' || d == '\u{201d}')) {
                        break;
                    }
                    if d == '\n' {
                        out.push_str("\\n");
                        changed = true;
                    } else if d != '\r' {
                        out.push(d);
                    }
                    i += 1;
                }
                out.push('"');
                i += 1;
            }
            '\'' => {
                changed = true;
                out.push('"');
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    let d = chars[i];
                    if d == '\\' && i + 1 < chars.len() {
                        if chars[i + 1] == '\'' {
                            out.push('\'');
                        } else {
                            out.push(d);
                            out.push(chars[i + 1]);
                        }
                        i += 2;
                        continue;
                    }
                    match d {
                        '"' => out.push_str("\\\""),
                        '\n' => out.push_str("\\n"),
                        '\r' => {}
                        other => out.push(other),
                    }
                    i += 1;
                }
                out.push('"');
                i += 1;
            }
            '/' if i + 1 < chars.len() && chars[i + 1] == '/' => {
                changed = true;
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            ',' => {
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                    changed = true;
                } else {
                    out.push(',');
                }
                i += 1;
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                match word.as_str() {
                    "true" | "false" | "null" => out.push_str(&word),
                    "True" => {
                        out.push_str("true");
                        changed = true;
                    }
                    "False" => {
                        out.push_str("false");
                        changed = true;
                    }
                    "None" | "undefined" | "nil" => {
                        out.push_str("null");
                        changed = true;
                    }
                    _ => {
                        // A bare word followed by a colon is an unquoted key; anything else is left alone.
                        let mut j = i;
                        while j < chars.len() && chars[j].is_whitespace() {
                            j += 1;
                        }
                        if j < chars.len() && chars[j] == ':' {
                            out.push('"');
                            out.push_str(&word);
                            out.push('"');
                            changed = true;
                        } else {
                            out.push_str(&word);
                        }
                    }
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    if changed {
        Some(out)
    } else {
        None
    }
}

/// The JSON value in a model's reply: like `extract_json`, but each candidate is also
/// tried after `repair_json`, outermost first — so a reply whose object has one slip is
/// not mistaken for the first well-formed array inside it.
pub fn extract_json_lenient(text: &str) -> Option<Json> {
    let trimmed = text.trim();
    if let Ok(v) = Json::parse(trimmed) {
        return Some(v);
    }
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' || b[i] == b'[' {
            let closer = if b[i] == b'{' { '}' } else { ']' };
            // `balanced_end` only understands double quotes; with single-quoted strings it can
            // stop early or late, so the last closer in the text is tried as well.
            let ends = [balanced_end(b, i), text.rfind(closer).map(|e| e + 1)];
            for end in ends.into_iter().flatten() {
                if end <= i {
                    continue;
                }
                let candidate = &text[i..end];
                if let Ok(v) = Json::parse(candidate) {
                    return Some(v);
                }
                if let Some(fixed) = repair_json(candidate) {
                    if let Ok(v) = Json::parse(&fixed) {
                        return Some(v);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Extract the contents of the first fenced code block (``` ... ```), if any.
/// Returns the whole trimmed text when there is no fence.
pub fn extract_code(text: &str) -> String {
    if let Some(start) = text.find("```") {
        let after = &text[start + 3..];
        // skip the info string (language tag) up to end of line
        let body_start = after.find('\n').map(|n| n + 1).unwrap_or(0);
        let body = &after[body_start..];
        if let Some(end) = body.find("```") {
            return body[..end].trim_end().to_string();
        }
        return body.trim_end().to_string();
    }
    text.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let src = r#"{"a": [1, 2.5, "x\né", true, null], "b": {"c": -3}}"#;
        let v = Json::parse(src).unwrap();
        assert_eq!(v.path(&["b", "c"]).unwrap().as_i64(), Some(-3));
        let again = Json::parse(&v.dump()).unwrap();
        assert_eq!(v, again);
        let pretty = Json::parse(&v.pretty()).unwrap();
        assert_eq!(v, pretty);
    }

    #[test]
    fn extract() {
        let v = extract_json("Sure! Here you go:\n```json\n{\"x\": [1, {\"y\": \"}\"}]}\n```\nDone.").unwrap();
        assert_eq!(v.get("x").unwrap().idx(0).unwrap().as_i64(), Some(1));
        assert!(extract_json("no json here").is_none());
        assert_eq!(extract_code("text\n```iris\ndef f():\n    pass\n```\nmore"), "def f():\n    pass");
    }

    /// Slips small models make in the envelope of a reply are repaired; the content is not touched.
    #[test]
    fn lenient_replies() {
        // Python-style literals, single quotes, a trailing comma, an unquoted key, a comment.
        let reply = "Here is the answer:\n{'title': 'It\\'s \"done\"', bullets: ['a', 'b',], \"ok\": True, \"next\": None, // note\n \"n\": 3,}\nHope it helps";
        let v = extract_json_lenient(reply).unwrap();
        assert_eq!(v.get("title").unwrap().as_str(), Some("It's \"done\""));
        assert_eq!(v.get("bullets").unwrap().idx(1).unwrap().as_str(), Some("b"));
        assert_eq!(v.get("ok").unwrap().as_bool(), Some(true));
        assert_eq!(v.get("next"), Some(&Json::Null));
        assert_eq!(v.get("n").unwrap().as_i64(), Some(3));
        // The outer object wins over a well-formed array inside it (strict extraction returns the array).
        let v = extract_json_lenient("{'tags': [\"x\", \"y\"], 'n': 1}").unwrap();
        assert_eq!(v.get("n").unwrap().as_i64(), Some(1));
        assert!(matches!(extract_json("{'tags': [\"x\", \"y\"], 'n': 1}"), Some(Json::Arr(_))));
        // Curly quotes and a raw line break inside a string.
        let v = extract_json_lenient("{\u{201c}text\u{201d}: \"two\nlines\"}").unwrap();
        assert_eq!(v.get("text").unwrap().as_str(), Some("two\nlines"));
        // Valid JSON is returned as it is, and words inside strings are never rewritten.
        let v = extract_json_lenient("{\"say\": \"None of it is True, really\"}").unwrap();
        assert_eq!(v.get("say").unwrap().as_str(), Some("None of it is True, really"));
        assert_eq!(repair_json("{\"a\": [1, 2], \"b\": \"x, }\"}"), None);
        // What cannot be repaired mechanically stays unparseable.
        assert!(extract_json_lenient("the answer is forty-two").is_none());
        assert!(extract_json_lenient("{\"a\": }").is_none());
    }
}
