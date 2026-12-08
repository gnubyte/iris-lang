//! f-string format specs (the Python mini-language subset Iris supports).

use crate::ir::FmtSpec;
use crate::types::Meta;
use crate::value::{display, fmt_float, Value};

/// Parse `[[fill]align][sign][0][width][,][.precision][type]`.
pub fn parse_fmt_spec(s: &str) -> Result<FmtSpec, String> {
    let chars: Vec<char> = s.chars().collect();
    let mut spec = FmtSpec { fill: ' ', ..FmtSpec::default() };
    let mut i = 0;
    let is_align = |c: char| matches!(c, '<' | '>' | '^' | '=');
    if chars.len() >= 2 && is_align(chars[1]) {
        spec.fill = chars[0];
        spec.align = Some(chars[1]);
        i = 2;
    } else if !chars.is_empty() && is_align(chars[0]) {
        spec.align = Some(chars[0]);
        i = 1;
    }
    if i < chars.len() && matches!(chars[i], '+' | '-' | ' ') {
        spec.sign = Some(chars[i]);
        i += 1;
    }
    if i < chars.len() && chars[i] == '#' {
        i += 1;
    }
    if i < chars.len() && chars[i] == '0' {
        spec.zero = true;
        i += 1;
    }
    let mut width = String::new();
    while i < chars.len() && chars[i].is_ascii_digit() {
        width.push(chars[i]);
        i += 1;
    }
    if !width.is_empty() {
        spec.width = width.parse().map_err(|_| "width is too large".to_string())?;
    }
    if i < chars.len() && (chars[i] == ',' || chars[i] == '_') {
        spec.comma = true;
        i += 1;
    }
    if i < chars.len() && chars[i] == '.' {
        i += 1;
        let mut prec = String::new();
        while i < chars.len() && chars[i].is_ascii_digit() {
            prec.push(chars[i]);
            i += 1;
        }
        if prec.is_empty() {
            return Err("expected digits after `.`".to_string());
        }
        spec.precision = Some(prec.parse().map_err(|_| "precision is too large".to_string())?);
    }
    if i < chars.len() {
        let t = chars[i];
        if !matches!(t, 'd' | 'f' | 'F' | 'e' | 'E' | 'g' | 'G' | 's' | 'x' | 'X' | 'b' | 'o' | '%' | 'n') {
            return Err(format!("unknown format type `{}`", t));
        }
        spec.ty = Some(t);
        i += 1;
    }
    if i < chars.len() {
        return Err(format!("unexpected `{}`", chars[i..].iter().collect::<String>()));
    }
    Ok(spec)
}

fn group_thousands(digits: &str) -> String {
    let (int_part, rest) = match digits.find(['.', 'e', 'E']) {
        Some(p) => (&digits[..p], &digits[p..]),
        None => (digits, ""),
    };
    let mut out = String::new();
    let n = int_part.len();
    for (i, c) in int_part.chars().enumerate() {
        if i > 0 && (n - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out.push_str(rest);
    out
}

/// `1.5e3` (Rust) -> `1.500000e+03` (Python).
fn py_exp(f: f64, prec: usize, upper: bool) -> String {
    let s = format!("{:.*e}", prec, f);
    let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let (sign, digits) = match exp.strip_prefix('-') {
        Some(d) => ('-', d),
        None => ('+', exp),
    };
    let out = format!("{}e{}{:0>2}", mant, sign, digits);
    if upper {
        out.to_uppercase()
    } else {
        out
    }
}

fn py_general(f: f64, prec: usize) -> String {
    let p = prec.max(1);
    if f == 0.0 {
        return "0".to_string();
    }
    let exp = f.abs().log10().floor() as i32;
    if exp < -4 || exp >= p as i32 {
        let s = py_exp(f, p - 1, false);
        // strip trailing zeros in the mantissa
        if let Some((mant, e)) = s.split_once('e') {
            let mant = if mant.contains('.') { mant.trim_end_matches('0').trim_end_matches('.') } else { mant };
            return format!("{}e{}", mant, e);
        }
        s
    } else {
        let decimals = (p as i32 - 1 - exp).max(0) as usize;
        let s = format!("{:.*}", decimals, f);
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s
        }
    }
}

/// Format the magnitude of a number (no sign), returning (is_negative, digits).
fn number_body(v: &Value, spec: &FmtSpec) -> Result<Option<(bool, String)>, String> {
    let ty = spec.ty;
    match v {
        Value::Int(_) | Value::Bool(_) => {
            let i = v.as_int();
            let neg = i < 0;
            let mag = i.unsigned_abs();
            let body = match ty {
                None | Some('d') | Some('n') => mag.to_string(),
                Some('x') => format!("{:x}", mag),
                Some('X') => format!("{:X}", mag),
                Some('b') => format!("{:b}", mag),
                Some('o') => format!("{:o}", mag),
                Some('s') => return Ok(None),
                Some(_) => return number_body(&Value::Float(i as f64), spec),
            };
            Ok(Some((neg, body)))
        }
        Value::Float(f) => {
            let neg = f.is_sign_negative() && !f.is_nan();
            let mag = f.abs();
            if !mag.is_finite() {
                return Ok(Some((neg, if mag.is_nan() { "nan".into() } else { "inf".into() })));
            }
            let body = match ty {
                Some('f') | Some('F') => format!("{:.*}", spec.precision.unwrap_or(6), mag),
                Some('e') => py_exp(mag, spec.precision.unwrap_or(6), false),
                Some('E') => py_exp(mag, spec.precision.unwrap_or(6), true),
                Some('g') | Some('G') => py_general(mag, spec.precision.unwrap_or(6)),
                Some('%') => format!("{:.*}%", spec.precision.unwrap_or(6), mag * 100.0),
                Some('d') | Some('x') | Some('X') | Some('b') | Some('o') => return Err("integer format used with a float".to_string()),
                Some('s') => return Ok(None),
                None | Some(_) => match spec.precision {
                    Some(p) => py_general(mag, p),
                    None => fmt_float(mag),
                },
            };
            Ok(Some((neg, body)))
        }
        _ => Ok(None),
    }
}

pub fn format_value(v: &Value, spec: &FmtSpec, meta: &Meta, repr: bool) -> Result<String, String> {
    let (sign, mut body, numeric) = match number_body(v, spec)? {
        Some((neg, digits)) => {
            let sign = if neg {
                "-"
            } else {
                match spec.sign {
                    Some('+') => "+",
                    Some(' ') => " ",
                    _ => "",
                }
            };
            (sign, digits, true)
        }
        None => {
            if matches!(spec.ty, Some('d') | Some('f') | Some('e') | Some('g') | Some('x') | Some('%')) && !matches!(v, Value::Int(_) | Value::Float(_) | Value::Bool(_)) {
                return Err(format!("format type `{}` needs a number, got {}", spec.ty.unwrap(), v.type_name()));
            }
            let mut s = display(v, meta, repr);
            if let Some(p) = spec.precision {
                s = s.chars().take(p).collect();
            }
            ("", s, false)
        }
    };
    if spec.comma && numeric {
        body = group_thousands(&body);
    }
    let len = sign.chars().count() + body.chars().count();
    if len >= spec.width {
        return Ok(format!("{}{}", sign, body));
    }
    let pad = spec.width - len;
    let (fill, align) = match (spec.align, spec.zero) {
        (Some(a), _) => (spec.fill, a),
        (None, true) if numeric => ('0', '='),
        (None, _) => (spec.fill, if numeric { '>' } else { '<' }),
    };
    let fill_str = |n: usize| -> String { std::iter::repeat(fill).take(n).collect() };
    Ok(match align {
        '<' => format!("{}{}{}", sign, body, fill_str(pad)),
        '^' => {
            let left = pad / 2;
            format!("{}{}{}{}", fill_str(left), sign, body, fill_str(pad - left))
        }
        '=' => format!("{}{}{}", sign, fill_str(pad), body),
        _ => format!("{}{}{}", fill_str(pad), sign, body),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(v: Value, spec: &str) -> String {
        format_value(&v, &parse_fmt_spec(spec).unwrap(), &Meta::default(), false).unwrap()
    }

    #[test]
    fn specs() {
        assert_eq!(f(Value::Float(3.14159), ".2f"), "3.14");
        assert_eq!(f(Value::Int(42), "05d"), "00042");
        assert_eq!(f(Value::Int(-42), "+d"), "-42");
        assert_eq!(f(Value::Int(1234567), ","), "1,234,567");
        assert_eq!(f(Value::Float(1234567.891), ",.2f"), "1,234,567.89");
        assert_eq!(f(Value::str("ab"), ">5"), "   ab");
        assert_eq!(f(Value::str("ab"), "*^6"), "**ab**");
        assert_eq!(f(Value::Float(0.256), ".1%"), "25.6%");
        assert_eq!(f(Value::Int(255), "x"), "ff");
        assert_eq!(f(Value::Float(1500.0), ".3e"), "1.500e+03");
        assert_eq!(f(Value::Int(7), ">4"), "   7");
        assert!(parse_fmt_spec("q").is_err());
    }
}
