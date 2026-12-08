//! Built-in functions and methods (the runtime half of `prelude.iris`).

use crate::convert::{from_json, to_json};
use crate::ir::B;
use crate::diag::Span;
use crate::interp::{floor_div, py_mod, Interp, Unwind, R};
use crate::json::Json;
use crate::value::*;
use std::cmp::Ordering;
use std::sync::Arc;

fn s(v: &Value) -> &str {
    v.as_str()
}

fn char_len(v: &str) -> usize {
    if v.is_ascii() {
        v.len()
    } else {
        v.chars().count()
    }
}

/// Byte offset -> character index.
fn char_index(text: &str, byte: usize) -> i64 {
    if text.is_ascii() {
        byte as i64
    } else {
        text[..byte].chars().count() as i64
    }
}

fn cmp_or_equal(a: &Value, b: &Value) -> Ordering {
    compare(a, b).unwrap_or(Ordering::Equal)
}

fn pad(text: &str, width: i64, fill: &str, mode: char) -> String {
    let len = char_len(text) as i64;
    if width <= len {
        return text.to_string();
    }
    let fill_char = fill.chars().next().unwrap_or(' ');
    let total = (width - len) as usize;
    let mk = |n: usize| -> String { std::iter::repeat(fill_char).take(n).collect() };
    match mode {
        '<' => format!("{}{}", text, mk(total)),
        '>' => format!("{}{}", mk(total), text),
        _ => {
            let left = total / 2;
            format!("{}{}{}", mk(left), text, mk(total - left))
        }
    }
}

fn all_chars(text: &str, f: impl Fn(char) -> bool) -> bool {
    !text.is_empty() && text.chars().all(f)
}

impl Interp {
    fn ok_none(&self) -> Value {
        Value::ok(Value::None)
    }

    fn io_err(&self, what: &str, path: &str, e: std::io::Error) -> Value {
        self.err(format!("{} {}: {}", what, path, e), "io")
    }

    fn sorted_by_keys(&self, items: &[Value], keys: &[Value], reverse: bool) -> Vec<Value> {
        let mut idx: Vec<usize> = (0..items.len().min(keys.len())).collect();
        if reverse {
            idx.sort_by(|&a, &b| cmp_or_equal(&keys[b], &keys[a]));
        } else {
            idx.sort_by(|&a, &b| cmp_or_equal(&keys[a], &keys[b]));
        }
        idx.into_iter().map(|i| items[i].clone()).collect()
    }

    pub fn call_builtin(&self, b: B, a: &mut Vec<Value>, span: Span) -> R<Value> {
        Ok(match b {
            B::Print | B::EPrint => {
                let sep = s(&a[0]).to_string();
                let end = s(&a[1]).to_string();
                let mut out = String::new();
                for (i, v) in a[2..].iter().enumerate() {
                    if i > 0 {
                        out.push_str(&sep);
                    }
                    out.push_str(&self.show(v));
                }
                out.push_str(&end);
                if b == B::Print {
                    self.rt.write_out(&out);
                } else {
                    eprint!("{}", out);
                }
                Value::None
            }
            B::Len => Value::Int(match &a[0] {
                Value::Str(x) => char_len(x) as i64,
                Value::List(x) | Value::Tuple(x) => x.len() as i64,
                Value::Dict(d) | Value::Set(d) => d.len() as i64,
                _ => 0,
            }),
            B::ToStr => match &a[0] {
                Value::Str(_) => a.swap_remove(0),
                other => Value::str(self.show(other)),
            },
            B::Repr => Value::str(self.repr(&a[0])),
            B::ParseInt => {
                let text = s(&a[0]).trim().replace('_', "");
                let base = a.get(1).map(|v| v.as_int()).unwrap_or(10);
                let (neg, digits) = match text.strip_prefix('-') {
                    Some(d) => (true, d.to_string()),
                    None => (false, text.strip_prefix('+').unwrap_or(&text).to_string()),
                };
                let digits = match base {
                    16 => digits.trim_start_matches("0x").trim_start_matches("0X").to_string(),
                    2 => digits.trim_start_matches("0b").trim_start_matches("0B").to_string(),
                    8 => digits.trim_start_matches("0o").trim_start_matches("0O").to_string(),
                    _ => digits,
                };
                match (2..=36).contains(&base).then(|| i64::from_str_radix(&digits, base as u32).ok()).flatten() {
                    Some(v) if !digits.is_empty() => Value::ok(Value::Int(if neg { -v } else { v })),
                    _ => self.err(format!("not a valid integer: {}", self.repr(&a[0])), "parse"),
                }
            }
            B::ParseFloat => {
                let text = s(&a[0]).trim().replace('_', "");
                match text.parse::<f64>() {
                    Ok(v) if !text.is_empty() => Value::ok(Value::Float(v)),
                    _ => self.err(format!("not a valid number: {}", self.repr(&a[0])), "parse"),
                }
            }
            B::FloatToInt => {
                let f = a[0].as_float();
                if !f.is_finite() || f.abs() >= 9.2e18 {
                    return self.trap(span, format!("cannot convert {} to int", fmt_float(f)));
                }
                Value::Int(f.trunc() as i64)
            }
            B::BoolToInt => Value::Int(a[0].as_bool() as i64),
            B::Truth => Value::Bool(a[0].truthy()),
            B::Abs => match &a[0] {
                Value::Int(i) => match i.checked_abs() {
                    Some(v) => Value::Int(v),
                    None => return self.trap(span, "integer overflow"),
                },
                Value::Float(f) => Value::Float(f.abs()),
                other => other.clone(),
            },
            B::MinOf | B::MaxOf => {
                let items = self.iter_items(&a[0]);
                let mut best: Option<&Value> = None;
                for x in items.iter() {
                    best = match best {
                        None => Some(x),
                        Some(cur) => {
                            let ord = cmp_or_equal(x, cur);
                            if (b == B::MinOf && ord == Ordering::Less) || (b == B::MaxOf && ord == Ordering::Greater) {
                                Some(x)
                            } else {
                                Some(cur)
                            }
                        }
                    };
                }
                match best {
                    Some(v) => v.clone(),
                    None => return self.trap(span, format!("{}() of an empty collection", if b == B::MinOf { "min" } else { "max" })),
                }
            }
            B::MinKey | B::MaxKey => {
                let items = self.iter_items(&a[0]);
                let keys = self.iter_items(&a[1]);
                let mut best: Option<usize> = None;
                for i in 0..items.len().min(keys.len()) {
                    best = match best {
                        None => Some(i),
                        Some(cur) => {
                            let ord = cmp_or_equal(&keys[i], &keys[cur]);
                            if (b == B::MinKey && ord == Ordering::Less) || (b == B::MaxKey && ord == Ordering::Greater) {
                                Some(i)
                            } else {
                                Some(cur)
                            }
                        }
                    };
                }
                match best {
                    Some(i) => items[i].clone(),
                    None => return self.trap(span, "min()/max() of an empty collection"),
                }
            }
            B::Sum => {
                let items = self.iter_items(&a[0]);
                let mut int_sum: i64 = 0;
                let mut float_sum: f64 = 0.0;
                let mut is_float = false;
                for x in items.iter() {
                    match x {
                        Value::Int(i) => {
                            if is_float {
                                float_sum += *i as f64;
                            } else {
                                int_sum = match int_sum.checked_add(*i) {
                                    Some(v) => v,
                                    None => return self.trap(span, "integer overflow in sum()"),
                                };
                            }
                        }
                        Value::Float(f) => {
                            if !is_float {
                                is_float = true;
                                float_sum = int_sum as f64;
                            }
                            float_sum += f;
                        }
                        Value::Bool(t) => int_sum += *t as i64,
                        _ => {}
                    }
                }
                if is_float {
                    Value::Float(float_sum)
                } else {
                    Value::Int(int_sum)
                }
            }
            B::RangeList => {
                let (start, stop, step) = (a[0].as_int(), a[1].as_int(), a[2].as_int());
                if step == 0 {
                    return self.trap(span, "range() step must not be zero");
                }
                let count = if step > 0 { (stop - start + step - 1).max(0) / step } else { (start - stop - step - 1).max(0) / -step };
                if count > 200_000_000 {
                    return self.trap(span, "range() is too large to turn into a list; loop over it with `for i in range(...)` instead");
                }
                let mut out = Vec::with_capacity(count as usize);
                let mut i = start;
                while (step > 0 && i < stop) || (step < 0 && i > stop) {
                    out.push(Value::Int(i));
                    i += step;
                }
                Value::list(out)
            }
            B::Sorted => {
                let mut items = self.iter_items(&a[0]).to_vec();
                if a[1].as_bool() {
                    items.sort_by(|x, y| cmp_or_equal(y, x));
                } else {
                    items.sort_by(cmp_or_equal);
                }
                Value::list(items)
            }
            B::SortedKey => {
                let items = self.iter_items(&a[0]);
                let keys = self.iter_items(&a[1]);
                Value::list(self.sorted_by_keys(&items, &keys, a[2].as_bool()))
            }
            B::Reversed => {
                let mut items = self.iter_items(&a[0]).to_vec();
                items.reverse();
                Value::list(items)
            }
            B::Enumerate => {
                let start = a[1].as_int();
                Value::list(self.iter_items(&a[0]).iter().enumerate().map(|(i, v)| Value::tuple(vec![Value::Int(start + i as i64), v.clone()])).collect())
            }
            B::Zip2 => {
                let (x, y) = (self.iter_items(&a[0]), self.iter_items(&a[1]));
                Value::list(x.iter().zip(y.iter()).map(|(p, q)| Value::tuple(vec![p.clone(), q.clone()])).collect())
            }
            B::Zip3 => {
                let (x, y, z) = (self.iter_items(&a[0]), self.iter_items(&a[1]), self.iter_items(&a[2]));
                Value::list(x.iter().zip(y.iter()).zip(z.iter()).map(|((p, q), r)| Value::tuple(vec![p.clone(), q.clone(), r.clone()])).collect())
            }
            B::Any => Value::Bool(self.iter_items(&a[0]).iter().any(|v| v.truthy())),
            B::All => Value::Bool(self.iter_items(&a[0]).iter().all(|v| v.truthy())),
            B::Round => {
                let f = a[0].as_float().round_ties_even();
                if !f.is_finite() || f.abs() >= 9.2e18 {
                    return self.trap(span, format!("cannot round {} to an int", fmt_float(a[0].as_float())));
                }
                Value::Int(f as i64)
            }
            B::RoundN => {
                let f = a[0].as_float();
                let n = a[1].as_int().clamp(-300, 300) as i32;
                let r = if n >= 0 && f.is_finite() {
                    // Formatting rounds the exact binary value correctly: round(2.675, 2) == 2.67.
                    format!("{:.*}", n as usize, f).parse::<f64>().unwrap_or(f)
                } else {
                    let scale = 10f64.powi(n);
                    (f * scale).round_ties_even() / scale
                };
                Value::Float(if r.is_finite() { r } else { f })
            }
            B::ToList => Value::list(self.iter_items(&a[0]).to_vec()),
            B::ToTuple => Value::tuple(self.iter_items(&a[0]).to_vec()),
            B::ToSet => Value::set(Dict::from_keys(self.iter_items(&a[0]).iter().cloned())),
            B::ToDict => {
                let mut d = Dict::new();
                for pair in self.iter_items(&a[0]).iter() {
                    let kv = pair.as_list();
                    if kv.len() == 2 {
                        d.insert(kv[0].clone(), kv[1].clone());
                    }
                }
                Value::dict(d)
            }
            B::Ord => {
                let text = s(&a[0]);
                let mut chars = text.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => Value::Int(c as i64),
                    _ => return self.trap(span, format!("ord() needs a single character, got {}", self.repr(&a[0]))),
                }
            }
            B::Chr => match u32::try_from(a[0].as_int()).ok().and_then(char::from_u32) {
                Some(c) => Value::str(c.to_string()),
                None => return self.trap(span, format!("chr({}) is not a valid character", a[0].as_int())),
            },
            B::Divmod => {
                let (x, y) = (a[0].as_int(), a[1].as_int());
                if y == 0 {
                    return self.trap(span, "integer division by zero");
                }
                match (floor_div(x, y), py_mod(x, y)) {
                    (Some(q), Some(r)) => Value::tuple(vec![Value::Int(q), Value::Int(r)]),
                    _ => return self.trap(span, "integer overflow"),
                }
            }
            B::Input => {
                self.rt.write_out(s(&a[0]));
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                Value::str(line.trim_end_matches(['\n', '\r']))
            }
            B::Exit => return Err(Unwind::Exit(a[0].as_int() as i32)),
            B::DictGet => match &a[0] {
                Value::Dict(d) => d.get(&a[1]).cloned().unwrap_or(Value::None),
                _ => Value::None,
            },
            B::DictGetOr => match &a[0] {
                Value::Dict(d) => d.get(&a[1]).cloned().unwrap_or_else(|| a[2].clone()),
                _ => a[2].clone(),
            },

            // ------------------------------------------------------ str
            B::StrUpper => Value::str(s(&a[0]).to_uppercase()),
            B::StrLower => Value::str(s(&a[0]).to_lowercase()),
            B::StrStrip | B::StrLstrip | B::StrRstrip => {
                let text = s(&a[0]);
                let out = match &a[1] {
                    Value::Str(chars) => {
                        let set: Vec<char> = chars.chars().collect();
                        match b {
                            B::StrStrip => text.trim_matches(|c| set.contains(&c)),
                            B::StrLstrip => text.trim_start_matches(|c| set.contains(&c)),
                            _ => text.trim_end_matches(|c| set.contains(&c)),
                        }
                    }
                    _ => match b {
                        B::StrStrip => text.trim(),
                        B::StrLstrip => text.trim_start(),
                        _ => text.trim_end(),
                    },
                };
                Value::str(out)
            }
            B::StrSplit => {
                let text = s(&a[0]);
                let max = a[2].as_int();
                match &a[1] {
                    Value::Str(sep) => {
                        if sep.is_empty() {
                            return self.trap(span, "split() with an empty separator");
                        }
                        if max >= 0 {
                            Value::str_list(text.splitn(max as usize + 1, &**sep).map(|p| p.to_string()))
                        } else {
                            Value::str_list(text.split(&**sep).map(|p| p.to_string()))
                        }
                    }
                    _ => {
                        if max >= 0 {
                            let mut out = Vec::new();
                            let mut rest = text.trim_start();
                            while !rest.is_empty() && (out.len() as i64) < max {
                                match rest.find(char::is_whitespace) {
                                    Some(p) => {
                                        out.push(rest[..p].to_string());
                                        rest = rest[p..].trim_start();
                                    }
                                    None => {
                                        out.push(rest.to_string());
                                        rest = "";
                                    }
                                }
                            }
                            if !rest.is_empty() {
                                out.push(rest.trim_end().to_string());
                            }
                            Value::str_list(out)
                        } else {
                            Value::str_list(text.split_whitespace().map(|p| p.to_string()))
                        }
                    }
                }
            }
            B::StrSplitlines => Value::str_list(s(&a[0]).lines().map(|p| p.to_string())),
            B::StrJoin => {
                let sep = s(&a[0]);
                let parts = self.iter_items(&a[1]);
                let mut out = String::new();
                for (i, p) in parts.iter().enumerate() {
                    if i > 0 {
                        out.push_str(sep);
                    }
                    match p {
                        Value::Str(x) => out.push_str(x),
                        other => out.push_str(&self.show(other)),
                    }
                }
                Value::str(out)
            }
            B::StrReplace => {
                let n = a[3].as_int();
                if n < 0 {
                    Value::str(s(&a[0]).replace(s(&a[1]), s(&a[2])))
                } else {
                    Value::str(s(&a[0]).replacen(s(&a[1]), s(&a[2]), n as usize))
                }
            }
            B::StrStartswith => Value::Bool(s(&a[0]).starts_with(s(&a[1]))),
            B::StrEndswith => Value::Bool(s(&a[0]).ends_with(s(&a[1]))),
            B::StrFind => {
                let text = s(&a[0]);
                let start = a[2].as_int().max(0) as usize;
                let byte_start = text.char_indices().nth(start).map(|(i, _)| i).unwrap_or(text.len());
                match text[byte_start..].find(s(&a[1])) {
                    Some(p) => Value::Int(char_index(text, byte_start + p)),
                    None => Value::Int(-1),
                }
            }
            B::StrRfind => {
                let text = s(&a[0]);
                match text.rfind(s(&a[1])) {
                    Some(p) => Value::Int(char_index(text, p)),
                    None => Value::Int(-1),
                }
            }
            B::StrIndex => {
                let text = s(&a[0]);
                match text.find(s(&a[1])) {
                    Some(p) => Value::Int(char_index(text, p)),
                    None => return self.trap(span, format!("substring {} not found (use `.find()` to get -1 instead)", self.repr(&a[1]))),
                }
            }
            B::StrCount => {
                let (text, sub) = (s(&a[0]), s(&a[1]));
                Value::Int(if sub.is_empty() { char_len(text) as i64 + 1 } else { text.matches(sub).count() as i64 })
            }
            B::StrIsdigit => Value::Bool(all_chars(s(&a[0]), |c| c.is_ascii_digit() || c.is_numeric())),
            B::StrIsalpha => Value::Bool(all_chars(s(&a[0]), char::is_alphabetic)),
            B::StrIsalnum => Value::Bool(all_chars(s(&a[0]), char::is_alphanumeric)),
            B::StrIsspace => Value::Bool(all_chars(s(&a[0]), char::is_whitespace)),
            B::StrIsupper => {
                let text = s(&a[0]);
                Value::Bool(text.chars().any(char::is_alphabetic) && !text.chars().any(char::is_lowercase))
            }
            B::StrIslower => {
                let text = s(&a[0]);
                Value::Bool(text.chars().any(char::is_alphabetic) && !text.chars().any(char::is_uppercase))
            }
            B::StrTitle => {
                let mut out = String::new();
                let mut start = true;
                for c in s(&a[0]).chars() {
                    if c.is_alphabetic() {
                        if start {
                            out.extend(c.to_uppercase());
                        } else {
                            out.extend(c.to_lowercase());
                        }
                        start = false;
                    } else {
                        out.push(c);
                        start = true;
                    }
                }
                Value::str(out)
            }
            B::StrCapitalize => {
                let text = s(&a[0]);
                let mut chars = text.chars();
                match chars.next() {
                    Some(first) => Value::str(format!("{}{}", first.to_uppercase(), chars.as_str().to_lowercase())),
                    None => Value::str(""),
                }
            }
            B::StrZfill => {
                let text = s(&a[0]);
                let width = a[1].as_int();
                let (sign, digits) = if text.starts_with('-') || text.starts_with('+') { (&text[..1], &text[1..]) } else { ("", text) };
                Value::str(format!("{}{}", sign, pad(digits, width - sign.len() as i64, "0", '>')))
            }
            B::StrLjust => Value::str(pad(s(&a[0]), a[1].as_int(), s(&a[2]), '<')),
            B::StrRjust => Value::str(pad(s(&a[0]), a[1].as_int(), s(&a[2]), '>')),
            B::StrCenter => Value::str(pad(s(&a[0]), a[1].as_int(), s(&a[2]), '^')),
            B::StrRemoveprefix => Value::str(s(&a[0]).strip_prefix(s(&a[1])).unwrap_or(s(&a[0]))),
            B::StrRemovesuffix => Value::str(s(&a[0]).strip_suffix(s(&a[1])).unwrap_or(s(&a[0]))),

            // --------------------------------------- list / dict / set (pure)
            B::ListIndex => match a[0].as_list().iter().position(|x| x == &a[1]) {
                Some(i) => Value::Int(i as i64),
                None => return self.trap(span, format!("{} is not in the list", self.repr(&a[1]))),
            },
            B::ListCount => Value::Int(a[0].as_list().iter().filter(|x| *x == &a[1]).count() as i64),
            B::ListCopy | B::DictCopy | B::SetCopy => a.swap_remove(0),
            B::DictKeys => match &a[0] {
                Value::Dict(d) => Value::list(d.keys().cloned().collect()),
                _ => Value::list(Vec::new()),
            },
            B::DictValues => match &a[0] {
                Value::Dict(d) => Value::list(d.values().cloned().collect()),
                _ => Value::list(Vec::new()),
            },
            B::DictItems => match &a[0] {
                Value::Dict(d) => Value::list(d.iter().map(|(k, v)| Value::tuple(vec![k.clone(), v.clone()])).collect()),
                _ => Value::list(Vec::new()),
            },
            B::SetUnion | B::SetIntersection | B::SetDifference => {
                let op = match b {
                    B::SetUnion => crate::ast::BinOp::BitOr,
                    B::SetIntersection => crate::ast::BinOp::BitAnd,
                    _ => crate::ast::BinOp::Sub,
                };
                let y = a.swap_remove(1);
                let x = a.swap_remove(0);
                self.binary(op, x, y, span)?
            }
            B::SetIssubset | B::SetIssuperset => match (&a[0], &a[1]) {
                (Value::Set(x), Value::Set(y)) => {
                    let (small, big) = if b == B::SetIssubset { (x, y) } else { (y, x) };
                    Value::Bool(small.keys().all(|k| big.contains(k)))
                }
                _ => Value::Bool(false),
            },

            // ------------------------------------------------ Option / Result
            B::OptUnwrap => match &a[0] {
                Value::None => return self.trap(span, "called `unwrap()` on `None`"),
                _ => a.swap_remove(0),
            },
            B::OptUnwrapOr => match &a[0] {
                Value::None => a.swap_remove(1),
                _ => a.swap_remove(0),
            },
            B::OptIsSome => Value::Bool(!a[0].is_none()),
            B::OptIsNone => Value::Bool(a[0].is_none()),
            B::ResUnwrap | B::ResExpect => match &a[0] {
                Value::Ok(v) => (**v).clone(),
                Value::Err(e) => {
                    let msg = e.field(0);
                    let prefix = if b == B::ResExpect { s(&a[1]).to_string() } else { "called `unwrap()` on an `Err`".to_string() };
                    return self.trap(span, format!("{}: {}", prefix, self.show(&msg)));
                }
                other => other.clone(),
            },
            B::ResUnwrapOr => match &a[0] {
                Value::Ok(v) => (**v).clone(),
                _ => a.swap_remove(1),
            },
            B::ResIsOk => Value::Bool(matches!(a[0], Value::Ok(_))),
            B::ResIsErr => Value::Bool(matches!(a[0], Value::Err(_))),
            B::ResOk => match &a[0] {
                Value::Ok(v) => (**v).clone(),
                _ => Value::None,
            },
            B::ResErr => match &a[0] {
                Value::Err(e) => (**e).clone(),
                _ => Value::None,
            },

            // ----------------------------------------------------------- Json
            B::JsonGet => match &a[0] {
                Value::Dict(d) => d.get(&a[1]).cloned().unwrap_or(Value::None),
                _ => Value::None,
            },
            B::JsonAt => match &a[0] {
                Value::List(items) => {
                    let i = a[1].as_int();
                    let n = items.len() as i64;
                    let j = if i < 0 { i + n } else { i };
                    if j >= 0 && j < n {
                        items[j as usize].clone()
                    } else {
                        Value::None
                    }
                }
                _ => Value::None,
            },
            B::JsonAsStr => match &a[0] {
                Value::Str(_) => a.swap_remove(0),
                _ => Value::None,
            },
            B::JsonAsInt => match &a[0] {
                Value::Int(_) => a.swap_remove(0),
                Value::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Value::Int(*f as i64),
                _ => Value::None,
            },
            B::JsonAsFloat => match &a[0] {
                Value::Int(i) => Value::Float(*i as f64),
                Value::Float(_) => a.swap_remove(0),
                _ => Value::None,
            },
            B::JsonAsBool => match &a[0] {
                Value::Bool(_) => a.swap_remove(0),
                _ => Value::None,
            },
            B::JsonAsList => match &a[0] {
                Value::List(_) => a.swap_remove(0),
                _ => Value::None,
            },
            B::JsonAsDict => match &a[0] {
                Value::Dict(_) => a.swap_remove(0),
                _ => Value::None,
            },
            B::JsonIsNull => Value::Bool(a[0].is_none()),
            B::JsonKeys => match &a[0] {
                Value::Dict(d) => Value::list(d.keys().cloned().collect()),
                _ => Value::list(Vec::new()),
            },
            B::JsonLoads => match Json::parse(s(&a[0])) {
                Ok(j) => Value::ok(from_json(&j)),
                Err(msg) => self.err(msg, "json"),
            },
            B::JsonDumps => {
                let j = to_json(&a[0], &self.prog);
                Value::str(if a[1].as_int() > 0 { j.pretty() } else { j.dump() })
            }

            // ------------------------------------------------------------- ui
            // Attach a message to an element's attributes. A `str` is the name of a string
            // event. Anything else is a typed message, stored as JSON so that the page hands it
            // back as plain data. A function is a value handler: it is applied to a placeholder
            // now, and the element's text takes the placeholder's place when the event fires.
            B::UiOn => {
                let mut attrs = match &a[0] {
                    Value::Dict(d) => (**d).clone(),
                    _ => Dict::new(),
                };
                let trigger = s(&a[3]).to_string();
                let enter = trigger == "enter";
                // Any other trigger ("tick", "keydown", "keyup", "pointerdown", "pointerup")
                // names its own attribute: `data-<trigger>` / `data-<trigger>-msg`.
                let custom = !trigger.is_empty() && !enter;
                match a[1].clone() {
                    Value::None => {}
                    Value::Str(name) => {
                        let key = if custom { format!("data-{}", trigger) } else if enter { "data-enter".to_string() } else { "data-on".to_string() };
                        attrs.insert(Value::str(key), Value::Str(name));
                        if !enter && !custom {
                            attrs.insert(Value::str("data-arg"), a[2].clone());
                        }
                    }
                    message => {
                        let is_handler = matches!(message, Value::Func(_));
                        let built = if is_handler { self.call_value(&message, vec![Value::str(crate::app::UI_VALUE)], span)? } else { message };
                        let text = to_json(&built, &self.prog).dump();
                        if is_handler && !text.contains(&Json::str(crate::app::UI_VALUE).dump()) {
                            return self.trap(
                                span,
                                "this value handler does not put the element's text into its message unchanged; pass the variant that receives it (`Msg.Draft`) or `lambda text: Msg.Rename(id, text)`, and convert the text in `update`",
                            );
                        }
                        let key = if custom { format!("data-{}-msg", trigger) } else if enter { "data-enter-msg".to_string() } else { "data-msg".to_string() };
                        attrs.insert(Value::str(key), Value::str(text));
                    }
                }
                Value::dict(attrs)
            }

            // ----------------------------------------------------------- math
            B::MathSqrt => {
                let x = a[0].as_float();
                if x < 0.0 {
                    return self.trap(span, format!("math.sqrt of a negative number ({})", fmt_float(x)));
                }
                Value::Float(x.sqrt())
            }
            B::MathFloor | B::MathCeil | B::MathTrunc => {
                let x = a[0].as_float();
                let r = match b {
                    B::MathFloor => x.floor(),
                    B::MathCeil => x.ceil(),
                    _ => x.trunc(),
                };
                if !r.is_finite() || r.abs() >= 9.2e18 {
                    return self.trap(span, format!("cannot convert {} to int", fmt_float(x)));
                }
                Value::Int(r as i64)
            }
            B::MathSin => Value::Float(a[0].as_float().sin()),
            B::MathCos => Value::Float(a[0].as_float().cos()),
            B::MathTan => Value::Float(a[0].as_float().tan()),
            B::MathAsin => Value::Float(a[0].as_float().asin()),
            B::MathAcos => Value::Float(a[0].as_float().acos()),
            B::MathAtan => Value::Float(a[0].as_float().atan()),
            B::MathAtan2 => Value::Float(a[0].as_float().atan2(a[1].as_float())),
            B::MathExp => Value::Float(a[0].as_float().exp()),
            B::MathLog | B::MathLog2 | B::MathLog10 => {
                let x = a[0].as_float();
                if x <= 0.0 {
                    return self.trap(span, format!("logarithm of a non-positive number ({})", fmt_float(x)));
                }
                Value::Float(match b {
                    B::MathLog2 => x.log2(),
                    B::MathLog10 => x.log10(),
                    _ => {
                        let base = a[1].as_float();
                        if (base - std::f64::consts::E).abs() < 1e-12 {
                            x.ln()
                        } else {
                            x.ln() / base.ln()
                        }
                    }
                })
            }
            B::MathPow => Value::Float(a[0].as_float().powf(a[1].as_float())),
            B::MathFabs => Value::Float(a[0].as_float().abs()),
            B::MathHypot => Value::Float(a[0].as_float().hypot(a[1].as_float())),
            B::MathIsnan => Value::Bool(a[0].as_float().is_nan()),
            B::MathIsinf => Value::Bool(a[0].as_float().is_infinite()),
            B::MathRadians => Value::Float(a[0].as_float().to_radians()),
            B::MathDegrees => Value::Float(a[0].as_float().to_degrees()),
            B::MathGcd => {
                let (mut x, mut y) = (a[0].as_int().unsigned_abs(), a[1].as_int().unsigned_abs());
                while y != 0 {
                    let t = x % y;
                    x = y;
                    y = t;
                }
                Value::Int(x as i64)
            }

            // ------------------------------------------------------------- fs
            B::FsRead => match std::fs::read_to_string(s(&a[0])) {
                Ok(text) => Value::ok(Value::str(text)),
                Err(e) => self.io_err("cannot read", s(&a[0]), e),
            },
            B::FsWrite => {
                let path = std::path::Path::new(s(&a[0]));
                if let Some(parent) = path.parent() {
                    if !parent.as_os_str().is_empty() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                }
                match std::fs::write(path, s(&a[1])) {
                    Ok(()) => self.ok_none(),
                    Err(e) => self.io_err("cannot write", s(&a[0]), e),
                }
            }
            B::FsAppend => {
                use std::io::Write;
                match std::fs::OpenOptions::new().create(true).append(true).open(s(&a[0])).and_then(|mut f| f.write_all(s(&a[1]).as_bytes())) {
                    Ok(()) => self.ok_none(),
                    Err(e) => self.io_err("cannot append to", s(&a[0]), e),
                }
            }
            B::FsExists => Value::Bool(std::path::Path::new(s(&a[0])).exists()),
            B::FsIsDir => Value::Bool(std::path::Path::new(s(&a[0])).is_dir()),
            B::FsList => match std::fs::read_dir(s(&a[0])) {
                Ok(rd) => {
                    let mut names: Vec<String> = rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
                    names.sort();
                    Value::ok(Value::str_list(names))
                }
                Err(e) => self.io_err("cannot list", s(&a[0]), e),
            },
            B::FsRemove => {
                let path = std::path::Path::new(s(&a[0]));
                let r = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
                match r {
                    Ok(()) => self.ok_none(),
                    Err(e) => self.io_err("cannot remove", s(&a[0]), e),
                }
            }
            B::FsMkdir => match std::fs::create_dir_all(s(&a[0])) {
                Ok(()) => self.ok_none(),
                Err(e) => self.io_err("cannot create directory", s(&a[0]), e),
            },

            // ------------------------------------------- time / rand / env
            B::TimeNow | B::TimeTime => Value::Float(crate::clock::unix_secs()),
            B::TimeMonotonic => Value::Float((crate::clock::unix_secs() - self.rt.started).max(0.0)),
            B::TimeSleep => {
                let secs = a[0].as_float();
                if secs > 0.0 && secs.is_finite() {
                    std::thread::sleep(std::time::Duration::from_secs_f64(secs));
                }
                Value::None
            }
            B::RandRandom => Value::Float((self.rt.next_u64() >> 11) as f64 / (1u64 << 53) as f64),
            B::RandUniform => {
                let (lo, hi) = (a[0].as_float(), a[1].as_float());
                let u = (self.rt.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
                Value::Float(lo + (hi - lo) * u)
            }
            B::RandRandint => {
                let (lo, hi) = (a[0].as_int(), a[1].as_int());
                if hi < lo {
                    return self.trap(span, format!("rand.randint({}, {}): empty range", lo, hi));
                }
                let width = (hi as i128 - lo as i128 + 1) as u128;
                Value::Int((lo as i128 + (self.rt.next_u64() as u128 % width) as i128) as i64)
            }
            B::RandChoice => {
                let items = a[0].as_list();
                if items.is_empty() {
                    return self.trap(span, "rand.choice() of an empty list");
                }
                items[(self.rt.next_u64() % items.len() as u64) as usize].clone()
            }
            B::RandSeed => {
                *self.rt.rng.lock().unwrap() = a[0].as_int() as u64;
                Value::None
            }
            B::EnvArgs => Value::str_list(self.rt.args.iter().cloned()),
            B::EnvGet => match std::env::var(s(&a[0])) {
                Ok(v) => Value::str(v),
                Err(_) => Value::None,
            },
            B::ProcRun => {
                let cmd: Vec<String> = a[0].as_list().iter().map(|v| s(v).to_string()).collect();
                if cmd.is_empty() {
                    return Ok(self.err("proc.run needs a non-empty command list", "proc"));
                }
                match run_process(&cmd, s(&a[1])) {
                    Ok((code, out, errs)) => Value::ok(Value::obj(self.prog.class_id("ProcResult"), vec![Value::Int(code as i64), Value::str(out), Value::str(errs)])),
                    Err(e) => self.err(format!("cannot run `{}`: {}", cmd[0], e), "proc"),
                }
            }

            // Mutating builtins never arrive here.
            B::ListAppend | B::ListExtend | B::ListInsert | B::ListPop | B::ListRemove | B::ListClear | B::ListReverse | B::ListSort | B::ListSortKey | B::DictSetdefault | B::DictUpdate | B::DictClear | B::DictPop | B::DictPopOr | B::SetAdd | B::SetRemove | B::SetDiscard | B::SetClear | B::RandShuffle => {
                return self.trap(span, "internal: mutating builtin called without a place");
            }
            // Network, LLM and browser builtins live in rtext.rs.
            _ => return self.call_ext(b, a, span),
        })
    }

    pub fn call_builtin_mut(&self, b: B, target: &mut Value, mut a: Vec<Value>, span: Span) -> R<Value> {
        match (b, target) {
            (B::ListAppend, Value::List(v)) => {
                Arc::make_mut(v).push(a.swap_remove(0));
                Ok(Value::None)
            }
            (B::ListExtend, Value::List(v)) => {
                let items = self.iter_items(&a[0]);
                Arc::make_mut(v).extend(items.iter().cloned());
                Ok(Value::None)
            }
            (B::ListInsert, Value::List(v)) => {
                let n = v.len() as i64;
                let i = a[0].as_int();
                let pos = if i < 0 { (i + n).max(0) } else { i.min(n) } as usize;
                Arc::make_mut(v).insert(pos, a.swap_remove(1));
                Ok(Value::None)
            }
            (B::ListPop, Value::List(v)) => {
                let n = v.len() as i64;
                if n == 0 {
                    return self.trap(span, "pop() from an empty list");
                }
                let i = a[0].as_int();
                let j = if i < 0 { i + n } else { i };
                if j < 0 || j >= n {
                    return self.trap(span, format!("pop index {} is out of range for a list of length {}", i, n));
                }
                Ok(Arc::make_mut(v).remove(j as usize))
            }
            (B::ListRemove, Value::List(v)) => match v.iter().position(|x| x == &a[0]) {
                Some(i) => {
                    Arc::make_mut(v).remove(i);
                    Ok(Value::None)
                }
                None => self.trap(span, format!("{} is not in the list", self.repr(&a[0]))),
            },
            (B::ListClear, Value::List(v)) => {
                Arc::make_mut(v).clear();
                Ok(Value::None)
            }
            (B::ListReverse, Value::List(v)) => {
                Arc::make_mut(v).reverse();
                Ok(Value::None)
            }
            (B::ListSort, Value::List(v)) => {
                let reverse = a[0].as_bool();
                let items = Arc::make_mut(v);
                if reverse {
                    items.sort_by(|x, y| compare(y, x).unwrap_or(Ordering::Equal));
                } else {
                    items.sort_by(|x, y| compare(x, y).unwrap_or(Ordering::Equal));
                }
                Ok(Value::None)
            }
            (B::ListSortKey, Value::List(v)) => {
                let keys = self.iter_items(&a[0]);
                let sorted = self.sorted_by_keys(v, &keys, a[1].as_bool());
                *Arc::make_mut(v) = sorted;
                Ok(Value::None)
            }
            (B::RandShuffle, Value::List(v)) => {
                let items = Arc::make_mut(v);
                for i in (1..items.len()).rev() {
                    let j = (self.rt.next_u64() % (i as u64 + 1)) as usize;
                    items.swap(i, j);
                }
                Ok(Value::None)
            }
            (B::DictSetdefault, Value::Dict(d)) => {
                if let Some(v) = d.get(&a[0]) {
                    return Ok(v.clone());
                }
                let default = a.swap_remove(1);
                Arc::make_mut(d).insert(a.swap_remove(0), default.clone());
                Ok(default)
            }
            (B::DictUpdate, Value::Dict(d)) => {
                if let Value::Dict(other) = &a[0] {
                    let target = Arc::make_mut(d);
                    for (k, v) in other.iter() {
                        target.insert(k.clone(), v.clone());
                    }
                }
                Ok(Value::None)
            }
            (B::DictClear, Value::Dict(d)) | (B::SetClear, Value::Set(d)) => {
                Arc::make_mut(d).clear();
                Ok(Value::None)
            }
            (B::DictPop, Value::Dict(d)) => match Arc::make_mut(d).remove(&a[0]) {
                Some(v) => Ok(v),
                None => self.trap(span, format!("key {} is not in the dict (use `.pop(key, default)` when it may be missing)", self.repr(&a[0]))),
            },
            (B::DictPopOr, Value::Dict(d)) => match Arc::make_mut(d).remove(&a[0]) {
                Some(v) => Ok(v),
                None => Ok(a.swap_remove(1)),
            },
            (B::SetAdd, Value::Set(d)) => {
                Arc::make_mut(d).insert(a.swap_remove(0), Value::None);
                Ok(Value::None)
            }
            (B::SetRemove, Value::Set(d)) => match Arc::make_mut(d).remove(&a[0]) {
                Some(_) => Ok(Value::None),
                None => self.trap(span, format!("{} is not in the set (use `.discard(x)` to ignore missing items)", self.repr(&a[0]))),
            },
            (B::SetDiscard, Value::Set(d)) => {
                Arc::make_mut(d).remove(&a[0]);
                Ok(Value::None)
            }
            (other, t) => self.trap(span, format!("internal: `{}` cannot modify a {}", crate::ir::builtin_name(other), t.type_name())),
        }
    }
}

/// Run a child process, feeding `stdin` and capturing output. Returns (exit code, stdout, stderr).
pub fn run_process(cmd: &[String], stdin: &str) -> Result<(i32, String, String), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(&cmd[0]).args(&cmd[1..]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    if let Some(mut pipe) = child.stdin.take() {
        // Write on a helper thread so a child that fills its stdout pipe cannot deadlock us.
        let data = stdin.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        });
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    Ok((out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string()))
}
