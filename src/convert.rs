//! Conversions between runtime values and JSON.
//!
//! * `to_json`   — any value -> JSON (driven by runtime tags).
//! * `from_json` — JSON -> dynamic `Json` value.
//! * `decode`    — JSON -> value of a given static type, with path-precise
//!                 errors. This is the gate every LLM answer passes through.
//! * `shape_of`  — a compact, model-readable description of a type's JSON shape.

use crate::ir::{CExpr, Program};
use crate::json::Json;
use crate::types::Type;
use crate::value::{Dict, Value};

pub fn to_json(v: &Value, prog: &Program) -> Json {
    match v {
        Value::None => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Int(i) => Json::Int(*i),
        Value::Float(f) => Json::Float(*f),
        Value::Str(s) => Json::Str(s.to_string()),
        Value::List(items) | Value::Tuple(items) => Json::Arr(items.iter().map(|x| to_json(x, prog)).collect()),
        Value::Set(d) => Json::Arr(d.keys().map(|x| to_json(x, prog)).collect()),
        Value::Dict(d) => {
            if d.keys().all(|k| matches!(k, Value::Str(_))) {
                Json::Obj(d.iter().map(|(k, v)| (k.as_str().to_string(), to_json(v, prog))).collect())
            } else {
                Json::Arr(d.iter().map(|(k, v)| Json::Arr(vec![to_json(k, prog), to_json(v, prog)])).collect())
            }
        }
        Value::Obj(o) => {
            let info = &prog.meta.classes[o.class as usize];
            Json::Obj(o.fields.iter().enumerate().map(|(i, f)| (info.fields.get(i).map(|x| x.name.clone()).unwrap_or_else(|| i.to_string()), to_json(f, prog))).collect())
        }
        Value::Enum(e) => {
            let info = &prog.meta.enums[e.enum_id as usize];
            let var = &info.variants[e.variant as usize];
            if e.fields.is_empty() && info.variants.iter().all(|v| v.fields.is_empty()) {
                Json::Str(var.name.clone())
            } else {
                let mut pairs = vec![("type".to_string(), Json::Str(var.name.clone()))];
                for (i, f) in e.fields.iter().enumerate() {
                    pairs.push((var.fields[i].0.clone(), to_json(f, prog)));
                }
                Json::Obj(pairs)
            }
        }
        Value::Ok(v) => Json::Obj(vec![("ok".to_string(), to_json(v, prog))]),
        Value::Err(v) => Json::Obj(vec![("err".to_string(), to_json(v, prog))]),
        Value::Func(_) | Value::Task(_) => Json::Null,
    }
}

pub fn from_json(j: &Json) -> Value {
    match j {
        Json::Null => Value::None,
        Json::Bool(b) => Value::Bool(*b),
        Json::Int(i) => Value::Int(*i),
        Json::Float(f) => Value::Float(*f),
        Json::Str(s) => Value::str(s),
        Json::Arr(items) => Value::list(items.iter().map(from_json).collect()),
        Json::Obj(pairs) => Value::dict(Dict::from_pairs(pairs.iter().map(|(k, v)| (Value::str(k), from_json(v))).collect())),
    }
}

fn brief(j: &Json) -> String {
    let s = j.dump();
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(60).collect::<String>())
    } else {
        s
    }
}

fn wrong(path: &str, want: &str, j: &Json) -> String {
    format!("{}: expected {}, found {} {}", path, want, j.type_name(), brief(j))
}

/// Decode JSON into a value of static type `ty`. Errors name the exact path.
pub fn decode(j: &Json, ty: &Type, prog: &Program, path: &str) -> Result<Value, String> {
    match ty {
        Type::Int => match j {
            Json::Int(i) => Ok(Value::Int(*i)),
            Json::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Ok(Value::Int(*f as i64)),
            _ => Err(wrong(path, "an integer", j)),
        },
        Type::Float => match j {
            Json::Int(i) => Ok(Value::Float(*i as f64)),
            Json::Float(f) => Ok(Value::Float(*f)),
            _ => Err(wrong(path, "a number", j)),
        },
        Type::Bool => match j {
            Json::Bool(b) => Ok(Value::Bool(*b)),
            _ => Err(wrong(path, "true or false", j)),
        },
        Type::Str => match j {
            Json::Str(s) => Ok(Value::str(s)),
            _ => Err(wrong(path, "a string", j)),
        },
        Type::NoneT => match j {
            Json::Null => Ok(Value::None),
            _ => Err(wrong(path, "null", j)),
        },
        Type::Json | Type::Unknown | Type::Var(_) | Type::Param(_) | Type::Never => Ok(from_json(j)),
        Type::Option(inner) => match j {
            Json::Null => Ok(Value::None),
            _ => decode(j, inner, prog, path),
        },
        Type::List(inner) => match j {
            Json::Arr(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (i, x) in items.iter().enumerate() {
                    out.push(decode(x, inner, prog, &format!("{}[{}]", path, i))?);
                }
                Ok(Value::list(out))
            }
            _ => Err(wrong(path, "an array", j)),
        },
        Type::Set(inner) => match j {
            Json::Arr(items) => {
                let mut out = Dict::new();
                for (i, x) in items.iter().enumerate() {
                    out.insert(decode(x, inner, prog, &format!("{}[{}]", path, i))?, Value::None);
                }
                Ok(Value::set(out))
            }
            _ => Err(wrong(path, "an array", j)),
        },
        Type::Tuple(ts) => match j {
            Json::Arr(items) if items.len() == ts.len() => {
                let mut out = Vec::new();
                for (i, (x, t)) in items.iter().zip(ts.iter()).enumerate() {
                    out.push(decode(x, t, prog, &format!("{}[{}]", path, i))?);
                }
                Ok(Value::tuple(out))
            }
            _ => Err(wrong(path, &format!("an array of exactly {} items", ts.len()), j)),
        },
        Type::Dict(k, v) => match j {
            Json::Obj(pairs) => {
                let mut out = Dict::new();
                for (key, val) in pairs {
                    let kv = match &**k {
                        Type::Str | Type::Json => Value::str(key),
                        other => match Json::parse(key) {
                            Ok(kj) => decode(&kj, other, prog, &format!("{} key", path))?,
                            Err(_) => return Err(format!("{}: key {:?} is not a valid {}", path, key, other.show(&prog.meta))),
                        },
                    };
                    out.insert(kv, decode(val, v, prog, &format!("{}.{}", path, key))?);
                }
                Ok(Value::dict(out))
            }
            Json::Arr(items) if !matches!(**k, Type::Str) => {
                let mut out = Dict::new();
                for (i, pair) in items.iter().enumerate() {
                    match pair {
                        Json::Arr(kv) if kv.len() == 2 => {
                            let key = decode(&kv[0], k, prog, &format!("{}[{}][0]", path, i))?;
                            let val = decode(&kv[1], v, prog, &format!("{}[{}][1]", path, i))?;
                            out.insert(key, val);
                        }
                        _ => return Err(wrong(&format!("{}[{}]", path, i), "a [key, value] pair", pair)),
                    }
                }
                Ok(Value::dict(out))
            }
            _ => Err(wrong(path, "an object", j)),
        },
        Type::Result(inner) => match j {
            Json::Obj(pairs) if pairs.len() == 1 && pairs[0].0 == "ok" => Ok(Value::ok(decode(&pairs[0].1, inner, prog, &format!("{}.ok", path))?)),
            Json::Obj(pairs) if pairs.len() == 1 && pairs[0].0 == "err" => Ok(Value::err(decode(&pairs[0].1, &Type::class(prog.error_class), prog, &format!("{}.err", path))?)),
            _ => Err(wrong(path, "{\"ok\": ...} or {\"err\": {...}}", j)),
        },
        Type::Class(cid, targs) => {
            let info = &prog.meta.classes[*cid as usize];
            let Json::Obj(pairs) = j else {
                return Err(wrong(path, &format!("an object ({})", info.name), j));
            };
            for (key, _) in pairs {
                if info.field_index(key).is_none() {
                    let names: Vec<&str> = info.fields.iter().map(|f| f.name.as_str()).collect();
                    return Err(format!("{}: unexpected field {:?} (the fields of {} are: {})", path, key, info.name, names.join(", ")));
                }
            }
            let mut fields = Vec::with_capacity(info.fields.len());
            for f in &info.fields {
                let sub = format!("{}.{}", path, f.name);
                // A field of a generic class has the type it gets from the type arguments (`T` -> `int`).
                let fty = f.ty.subst(targs);
                match j.get(&f.name) {
                    Some(x) => fields.push(decode(x, &fty, prog, &sub)?),
                    None => match (&f.default, &fty) {
                        (Some(CExpr::Const(v)), _) => fields.push(v.clone()),
                        (_, Type::Option(_)) => fields.push(Value::None),
                        _ => return Err(format!("{}: missing required field (a {})", sub, fty.show(&prog.meta))),
                    },
                }
            }
            Ok(Value::obj(*cid, fields))
        }
        Type::Enum(eid, targs) => {
            let info = &prog.meta.enums[*eid as usize];
            let names: Vec<&str> = info.variants.iter().map(|v| v.name.as_str()).collect();
            let make = |vi: usize, obj: Option<&Json>| -> Result<Value, String> {
                let var = &info.variants[vi];
                let mut fields = Vec::new();
                for (fname, fty) in &var.fields {
                    let sub = format!("{}.{}", path, fname);
                    let fty = &fty.subst(targs);
                    match obj.and_then(|o| o.get(fname)) {
                        Some(x) => fields.push(decode(x, fty, prog, &sub)?),
                        None => match fty {
                            Type::Option(_) => fields.push(Value::None),
                            _ => return Err(format!("{}: missing required field of variant {} (a {})", sub, var.name, fty.show(&prog.meta))),
                        },
                    }
                }
                Ok(Value::Enum(std::sync::Arc::new(crate::value::EnumVal { enum_id: *eid, variant: vi as u32, fields })))
            };
            match j {
                Json::Str(s) => match info.variant_index(s) {
                    Some(vi) => make(vi, None),
                    None => Err(format!("{}: {:?} is not a variant of {} (one of: {})", path, s, info.name, names.join(", "))),
                },
                Json::Obj(pairs) => {
                    if let Some(Json::Str(tag)) = j.get("type") {
                        return match info.variant_index(tag) {
                            Some(vi) => make(vi, Some(j)),
                            None => Err(format!("{}.type: {:?} is not a variant of {} (one of: {})", path, tag, info.name, names.join(", "))),
                        };
                    }
                    if pairs.len() == 1 {
                        if let Some(vi) = info.variant_index(&pairs[0].0) {
                            return make(vi, Some(&pairs[0].1));
                        }
                    }
                    Err(format!("{}: expected an object with a \"type\" field naming the variant of {} (one of: {})", path, info.name, names.join(", ")))
                }
                _ => Err(wrong(path, &format!("a variant of {} (one of: {})", info.name, names.join(", ")), j)),
            }
        }
        Type::Fn(..) | Type::Task(_) => Err(format!("{}: functions and tasks cannot be represented as JSON", path)),
        Type::Iface(_) => Err(format!("{}: a value of the interface type {} cannot be decoded from JSON (the data does not say which class it is)", path, ty.show(&prog.meta))),
    }
}

/// A compact description of the JSON shape of a type, for prompts.
/// Example: `{"title": string, "tags": [string], "score": number, "kind": "A" | "B"}`
pub fn shape_of(ty: &Type, prog: &Program) -> String {
    let mut seen = Vec::new();
    shape(ty, prog, &mut seen)
}

fn shape(ty: &Type, prog: &Program, seen: &mut Vec<u32>) -> String {
    match ty {
        Type::Int => "integer".into(),
        Type::Float => "number".into(),
        Type::Bool => "true | false".into(),
        Type::Str => "string".into(),
        Type::NoneT => "null".into(),
        Type::Json | Type::Unknown | Type::Var(_) | Type::Param(_) | Type::Never => "any JSON value".into(),
        Type::Option(x) => format!("{} | null", shape(x, prog, seen)),
        Type::List(x) | Type::Set(x) => format!("[{}, ...]", shape(x, prog, seen)),
        Type::Tuple(ts) => format!("[{}]", ts.iter().map(|t| shape(t, prog, seen)).collect::<Vec<_>>().join(", ")),
        Type::Dict(k, v) => match &**k {
            Type::Str => format!("{{<string key>: {}, ...}}", shape(v, prog, seen)),
            other => format!("{{<{} key as string>: {}, ...}}", other.show(&prog.meta), shape(v, prog, seen)),
        },
        Type::Result(x) => format!("{{\"ok\": {}}} | {{\"err\": {{\"msg\": string, \"kind\": string}}}}", shape(x, prog, seen)),
        Type::Class(cid, targs) => {
            let info = &prog.meta.classes[*cid as usize];
            if seen.contains(cid) {
                return format!("<{} object, same shape as above>", info.name);
            }
            seen.push(*cid);
            let fields: Vec<String> = info
                .fields
                .iter()
                .map(|f| {
                    let optional = f.default.is_some() || matches!(f.ty, Type::Option(_));
                    format!("\"{}\"{}: {}", f.name, if optional && f.default.is_some() { " (optional)" } else { "" }, shape(&f.ty.subst(targs), prog, seen))
                })
                .collect();
            seen.pop();
            format!("{{{}}}", fields.join(", "))
        }
        Type::Enum(eid, targs) => {
            let info = &prog.meta.enums[*eid as usize];
            let alts: Vec<String> = info
                .variants
                .iter()
                .map(|v| {
                    if v.fields.is_empty() && info.variants.iter().all(|x| x.fields.is_empty()) {
                        format!("\"{}\"", v.name)
                    } else {
                        let mut parts = vec![format!("\"type\": \"{}\"", v.name)];
                        for (n, t) in &v.fields {
                            parts.push(format!("\"{}\": {}", n, shape(&t.subst(targs), prog, seen)));
                        }
                        format!("{{{}}}", parts.join(", "))
                    }
                })
                .collect();
            alts.join(" | ")
        }
        Type::Fn(..) | Type::Task(_) | Type::Iface(_) => "<not representable>".into(),
    }
}

/// JSON Schema for a type, in the strict subset that structured-output APIs
/// accept (closed objects, every property required). `None` when the type
/// cannot be expressed that way (recursive classes, tuples, open maps, ...);
/// the reply is then validated by `decode` alone, as always.
pub fn schema_of(ty: &Type, prog: &Program) -> Option<Json> {
    let mut seen = Vec::new();
    schema(ty, prog, &mut seen)
}

fn schema(ty: &Type, prog: &Program, seen: &mut Vec<u32>) -> Option<Json> {
    let simple = |name: &str| Json::obj(vec![("type", Json::str(name))]);
    Some(match ty {
        Type::Int => simple("integer"),
        Type::Float => simple("number"),
        Type::Bool => simple("boolean"),
        Type::Str => simple("string"),
        Type::NoneT => simple("null"),
        Type::List(x) | Type::Set(x) => Json::obj(vec![("type", Json::str("array")), ("items", schema(x, prog, seen)?)]),
        Type::Option(x) => Json::obj(vec![("anyOf", Json::Arr(vec![schema(x, prog, seen)?, simple("null")]))]),
        Type::Class(cid, targs) => {
            if seen.contains(cid) {
                return None;
            }
            seen.push(*cid);
            let info = &prog.meta.classes[*cid as usize];
            let mut props = Vec::new();
            for f in &info.fields {
                props.push((f.name.clone(), schema(&f.ty.subst(targs), prog, seen)?));
            }
            seen.pop();
            Json::obj(vec![
                ("type", Json::str("object")),
                ("properties", Json::Obj(props)),
                ("required", Json::Arr(info.fields.iter().map(|f| Json::str(f.name.clone())).collect())),
                ("additionalProperties", Json::Bool(false)),
            ])
        }
        Type::Enum(eid, targs) => {
            let info = &prog.meta.enums[*eid as usize];
            if info.variants.iter().all(|v| v.fields.is_empty()) {
                Json::obj(vec![("type", Json::str("string")), ("enum", Json::Arr(info.variants.iter().map(|v| Json::str(v.name.clone())).collect()))])
            } else {
                let mut alts = Vec::new();
                for v in &info.variants {
                    let mut props = vec![("type".to_string(), Json::obj(vec![("type", Json::str("string")), ("enum", Json::Arr(vec![Json::str(v.name.clone())]))]))];
                    let mut required = vec![Json::str("type")];
                    for (n, t) in &v.fields {
                        props.push((n.clone(), schema(&t.subst(targs), prog, seen)?));
                        required.push(Json::str(n.clone()));
                    }
                    alts.push(Json::obj(vec![("type", Json::str("object")), ("properties", Json::Obj(props)), ("required", Json::Arr(required)), ("additionalProperties", Json::Bool(false))]));
                }
                Json::obj(vec![("anyOf", Json::Arr(alts))])
            }
        }
        _ => return None,
    })
}
