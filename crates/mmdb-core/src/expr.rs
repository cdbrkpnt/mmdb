//! Aggregation expressions: `"$path"` field references, `"$$VAR"`
//! variables, `{"$op": args}` operators, and literals.

use std::collections::HashMap;

use mmdb_types::value::compare;
use mmdb_types::{json, time, Document, Path, TypeTag, Value};

use crate::error::{EngineError, Result};

pub type Vars = HashMap<String, Value>;

pub fn eval(expr: &Value, root: &Value, vars: &Vars) -> Result<Value> {
    match expr {
        Value::Text(s) if s.starts_with("$$") => {
            let (name, rest) = match s[2..].find('.') {
                Some(i) => (&s[2..2 + i], Some(&s[3 + i..])),
                None => (&s[2..], None),
            };
            let base = match name {
                "ROOT" | "CURRENT" => root.clone(),
                "NOW" => Value::Timestamp(time::now_nanos()),
                _ => vars.get(name).cloned().unwrap_or(Value::Null),
            };
            Ok(match rest {
                Some(p) => Path::parse(p)?.get(&base).cloned().unwrap_or(Value::Null),
                None => base,
            })
        }
        Value::Text(s) if s.starts_with('$') && s.len() > 1 => Ok(resolve_field(root, &Path::parse(&s[1..])?)),
        Value::Map(m) => {
            if m.len() == 1 {
                let (k, v) = m.iter().next().unwrap();
                if k.starts_with('$') {
                    return apply(k, v, root, vars);
                }
            }
            let mut out = Document::new();
            for (k, v) in m {
                out.insert(k.clone(), eval(v, root, vars)?);
            }
            Ok(Value::Map(out))
        }
        Value::Array(a) => Ok(Value::Array(a.iter().map(|e| eval(e, root, vars)).collect::<Result<_>>()?)),
        other => Ok(other.clone()),
    }
}

fn args(v: &Value, root: &Value, vars: &Vars) -> Result<Vec<Value>> {
    match v {
        Value::Array(a) => a.iter().map(|e| eval(e, root, vars)).collect(),
        other => Ok(vec![eval(other, root, vars)?]),
    }
}

fn num(v: &Value, op: &str) -> Result<f64> {
    v.as_f64().ok_or_else(|| EngineError::bad(format!("{op}: expected number, got {}", v.type_tag().name())))
}

fn numeric_result(f: f64, all_int: bool) -> Value {
    if all_int && f.fract() == 0.0 && f.abs() < 9.0e18 {
        Value::Int(f as i64)
    } else {
        Value::Float(f)
    }
}

fn apply(op: &str, arg: &Value, root: &Value, vars: &Vars) -> Result<Value> {
    Ok(match op {
        "$literal" => arg.clone(),
        // ---- arithmetic
        "$add" => {
            let a = args(arg, root, vars)?;
            if let Some(Value::Timestamp(t)) = a.first() {
                let mut t = *t;
                for x in &a[1..] {
                    t += match x {
                        Value::Duration(d) => *d,
                        other => (num(other, op)? * 1e6) as i64, // milliseconds
                    };
                }
                return Ok(Value::Timestamp(t));
            }
            let all_int = a.iter().all(|x| matches!(x, Value::Int(_)));
            let mut s = 0.0;
            for x in &a {
                if x.is_null() {
                    return Ok(Value::Null);
                }
                s += num(x, op)?;
            }
            numeric_result(s, all_int)
        }
        "$subtract" => {
            let a = args(arg, root, vars)?;
            if a.len() != 2 {
                return Err(EngineError::bad("$subtract needs 2 args"));
            }
            match (&a[0], &a[1]) {
                (Value::Timestamp(x), Value::Timestamp(y)) => Value::Duration(x - y),
                (Value::Timestamp(x), Value::Duration(d)) => Value::Timestamp(x - d),
                (x, y) if x.is_null() || y.is_null() => Value::Null,
                (x, y) => numeric_result(num(x, op)? - num(y, op)?, matches!((x, y), (Value::Int(_), Value::Int(_)))),
            }
        }
        "$multiply" => {
            let a = args(arg, root, vars)?;
            let all_int = a.iter().all(|x| matches!(x, Value::Int(_)));
            let mut p = 1.0;
            for x in &a {
                if x.is_null() {
                    return Ok(Value::Null);
                }
                p *= num(x, op)?;
            }
            numeric_result(p, all_int)
        }
        "$divide" => {
            let a = args(arg, root, vars)?;
            if a.len() != 2 {
                return Err(EngineError::bad("$divide needs 2 args"));
            }
            if a[0].is_null() || a[1].is_null() {
                return Ok(Value::Null);
            }
            let d = num(&a[1], op)?;
            if d == 0.0 {
                return Err(EngineError::bad("$divide by zero"));
            }
            Value::Float(num(&a[0], op)? / d)
        }
        "$mod" => {
            let a = args(arg, root, vars)?;
            if a.len() != 2 {
                return Err(EngineError::bad("$mod needs 2 args"));
            }
            match (&a[0], &a[1]) {
                (Value::Int(x), Value::Int(y)) if *y != 0 => Value::Int(x % y),
                (x, y) => Value::Float(num(x, op)? % num(y, op)?),
            }
        }
        "$abs" | "$floor" | "$ceil" | "$round" | "$sqrt" | "$exp" | "$ln" | "$log10" | "$trunc" => {
            let a = args(arg, root, vars)?;
            let x = &a[0];
            if x.is_null() {
                return Ok(Value::Null);
            }
            let f = num(x, op)?;
            let r = match op {
                "$abs" => f.abs(),
                "$floor" => f.floor(),
                "$ceil" => f.ceil(),
                "$round" => {
                    let places = a.get(1).and_then(|p| p.as_i64()).unwrap_or(0);
                    let m = 10f64.powi(places as i32);
                    (f * m).round() / m
                }
                "$trunc" => f.trunc(),
                "$sqrt" => f.sqrt(),
                "$exp" => f.exp(),
                "$ln" => f.ln(),
                _ => f.log10(),
            };
            numeric_result(r, matches!(x, Value::Int(_)) && op != "$sqrt" && op != "$exp" && op != "$ln" && op != "$log10")
        }
        "$pow" => {
            let a = args(arg, root, vars)?;
            Value::Float(num(&a[0], op)?.powf(num(&a[1], op)?))
        }
        "$max" | "$min" => {
            let a = args(arg, root, vars)?;
            let mut best: Option<Value> = None;
            for x in a.into_iter().flat_map(|x| match x {
                Value::Array(a) => a,
                other => vec![other],
            }) {
                if x.is_null() {
                    continue;
                }
                best = Some(match best {
                    None => x,
                    Some(b) => {
                        let c = compare(&x, &b);
                        if (op == "$max" && c == std::cmp::Ordering::Greater) || (op == "$min" && c == std::cmp::Ordering::Less) {
                            x
                        } else {
                            b
                        }
                    }
                });
            }
            best.unwrap_or(Value::Null)
        }
        "$avg" | "$sum" => {
            let a = args(arg, root, vars)?;
            let vals: Vec<f64> = a
                .into_iter()
                .flat_map(|x| match x {
                    Value::Array(a) => a,
                    other => vec![other],
                })
                .filter_map(|x| x.as_f64())
                .collect();
            if op == "$sum" {
                Value::Float(vals.iter().sum())
            } else if vals.is_empty() {
                Value::Null
            } else {
                Value::Float(vals.iter().sum::<f64>() / vals.len() as f64)
            }
        }
        // ---- comparison
        "$eq" | "$ne" | "$gt" | "$gte" | "$lt" | "$lte" | "$cmp" => {
            let a = args(arg, root, vars)?;
            if a.len() != 2 {
                return Err(EngineError::bad(format!("{op} needs 2 args")));
            }
            let c = compare(&a[0], &a[1]);
            use std::cmp::Ordering::*;
            match op {
                "$eq" => Value::Bool(c == Equal),
                "$ne" => Value::Bool(c != Equal),
                "$gt" => Value::Bool(c == Greater),
                "$gte" => Value::Bool(c != Less),
                "$lt" => Value::Bool(c == Less),
                "$lte" => Value::Bool(c != Greater),
                _ => Value::Int(match c {
                    Less => -1,
                    Equal => 0,
                    Greater => 1,
                }),
            }
        }
        // ---- boolean / conditional
        "$and" => {
            for e in arg.as_array().cloned().unwrap_or_else(|| vec![arg.clone()]) {
                if !eval(&e, root, vars)?.truthy() {
                    return Ok(Value::Bool(false));
                }
            }
            Value::Bool(true)
        }
        "$or" => {
            for e in arg.as_array().cloned().unwrap_or_else(|| vec![arg.clone()]) {
                if eval(&e, root, vars)?.truthy() {
                    return Ok(Value::Bool(true));
                }
            }
            Value::Bool(false)
        }
        "$not" => Value::Bool(!args(arg, root, vars)?[0].truthy()),
        "$cond" => {
            let (c, t, f) = match arg {
                Value::Array(a) if a.len() == 3 => (&a[0], &a[1], &a[2]),
                Value::Map(m) => (
                    m.get("if").ok_or_else(|| EngineError::bad("$cond.if"))?,
                    m.get("then").ok_or_else(|| EngineError::bad("$cond.then"))?,
                    m.get("else").ok_or_else(|| EngineError::bad("$cond.else"))?,
                ),
                _ => return Err(EngineError::bad("$cond form")),
            };
            if eval(c, root, vars)?.truthy() {
                eval(t, root, vars)?
            } else {
                eval(f, root, vars)?
            }
        }
        "$ifNull" => {
            let a = args(arg, root, vars)?;
            a.into_iter().find(|v| !v.is_null()).unwrap_or(Value::Null)
        }
        "$switch" => {
            let m = arg.as_map().ok_or_else(|| EngineError::bad("$switch form"))?;
            for b in m.get("branches").and_then(|b| b.as_array()).ok_or_else(|| EngineError::bad("$switch.branches"))? {
                let bm = b.as_map().ok_or_else(|| EngineError::bad("$switch branch"))?;
                if eval(bm.get("case").ok_or_else(|| EngineError::bad("case"))?, root, vars)?.truthy() {
                    return eval(bm.get("then").ok_or_else(|| EngineError::bad("then"))?, root, vars);
                }
            }
            match m.get("default") {
                Some(d) => eval(d, root, vars)?,
                None => Value::Null,
            }
        }
        // ---- strings
        "$concat" => {
            let mut s = String::new();
            for v in args(arg, root, vars)? {
                match v {
                    Value::Null => return Ok(Value::Null),
                    Value::Text(t) => s.push_str(&t),
                    other => s.push_str(&to_string(&other)),
                }
            }
            Value::Text(s)
        }
        "$toLower" | "$toUpper" | "$trim" | "$strLenCP" | "$toString" | "$toInt" | "$toDouble" | "$toBool" | "$toDate" | "$type" | "$size"
        | "$reverseArray" | "$isArray" | "$isNumber" => {
            let v = args(arg, root, vars)?.into_iter().next().unwrap_or(Value::Null);
            match op {
                "$type" => Value::Text(v.type_tag().name().to_string()),
                "$isArray" => Value::Bool(matches!(v, Value::Array(_))),
                "$isNumber" => Value::Bool(v.is_numeric()),
                _ if v.is_null() => Value::Null,
                "$toLower" => Value::Text(to_string(&v).to_lowercase()),
                "$toUpper" => Value::Text(to_string(&v).to_uppercase()),
                "$trim" => Value::Text(to_string(&v).trim().to_string()),
                "$strLenCP" => Value::Int(to_string(&v).chars().count() as i64),
                "$toString" => Value::Text(to_string(&v)),
                "$toInt" => match &v {
                    Value::Text(s) => s.trim().parse::<f64>().map(|f| Value::Int(f as i64)).map_err(|_| EngineError::bad(format!("$toInt: {s}")))?,
                    Value::Bool(b) => Value::Int(*b as i64),
                    Value::Timestamp(t) => Value::Int(t / 1_000_000),
                    other => Value::Int(num(other, op)? as i64),
                },
                "$toDouble" => match &v {
                    Value::Text(s) => Value::Float(s.trim().parse().map_err(|_| EngineError::bad(format!("$toDouble: {s}")))?),
                    other => Value::Float(num(other, op)?),
                },
                "$toBool" => Value::Bool(v.truthy()),
                "$toDate" => match &v {
                    Value::Text(s) => Value::Timestamp(time::parse_rfc3339(s)?),
                    Value::Int(ms) => Value::Timestamp(ms * 1_000_000),
                    Value::Float(ms) => Value::Timestamp((*ms * 1e6) as i64),
                    Value::Timestamp(_) => v,
                    _ => return Err(EngineError::bad("$toDate: unsupported")),
                },
                "$size" => Value::Int(v.as_array().map(|a| a.len()).ok_or_else(|| EngineError::bad("$size: not an array"))? as i64),
                "$reverseArray" => {
                    let mut a = v.as_array().cloned().ok_or_else(|| EngineError::bad("$reverseArray"))?;
                    a.reverse();
                    Value::Array(a)
                }
                _ => unreachable!(),
            }
        }
        "$substr" | "$substrCP" => {
            let a = args(arg, root, vars)?;
            let s = to_string(&a[0]);
            let start = a.get(1).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as usize;
            let len = a.get(2).and_then(|v| v.as_i64()).unwrap_or(i64::MAX).max(0) as usize;
            Value::Text(s.chars().skip(start).take(len).collect())
        }
        "$split" => {
            let a = args(arg, root, vars)?;
            let s = to_string(&a[0]);
            let sep = a.get(1).map(to_string).unwrap_or_else(|| " ".into());
            Value::Array(s.split(sep.as_str()).map(|p| Value::Text(p.to_string())).collect())
        }
        "$indexOfCP" => {
            let a = args(arg, root, vars)?;
            let s = to_string(&a[0]);
            let sub = to_string(&a[1]);
            Value::Int(s.find(&sub).map(|i| s[..i].chars().count() as i64).unwrap_or(-1))
        }
        "$regexMatch" => {
            let m = arg.as_map().ok_or_else(|| EngineError::bad("$regexMatch form"))?;
            let input = to_string(&eval(m.get("input").ok_or_else(|| EngineError::bad("input"))?, root, vars)?);
            let pat = to_string(&eval(m.get("regex").ok_or_else(|| EngineError::bad("regex"))?, root, vars)?);
            let opts = m.get("options").map(to_string).unwrap_or_default();
            Value::Bool(regex_match(&pat, &opts, &input)?)
        }
        // ---- arrays
        "$arrayElemAt" => {
            let a = args(arg, root, vars)?;
            let arr = a[0].as_array().ok_or_else(|| EngineError::bad("$arrayElemAt: not an array"))?;
            let i = a[1].as_i64().ok_or_else(|| EngineError::bad("$arrayElemAt: index"))?;
            let idx = if i < 0 { arr.len() as i64 + i } else { i };
            arr.get(idx.max(0) as usize).cloned().unwrap_or(Value::Null)
        }
        "$first" | "$last" => {
            let v = args(arg, root, vars)?.into_iter().next().unwrap_or(Value::Null);
            match v {
                Value::Array(a) => (if op == "$first" { a.first() } else { a.last() }).cloned().unwrap_or(Value::Null),
                _ => Value::Null,
            }
        }
        "$in" => {
            let a = args(arg, root, vars)?;
            let arr = a.get(1).and_then(|x| x.as_array()).ok_or_else(|| EngineError::bad("$in: second arg must be an array"))?;
            Value::Bool(arr.iter().any(|x| compare(x, &a[0]) == std::cmp::Ordering::Equal))
        }
        "$concatArrays" | "$setUnion" => {
            let mut out = Vec::new();
            for v in args(arg, root, vars)? {
                match v {
                    Value::Array(a) => out.extend(a),
                    Value::Null => return Ok(Value::Null),
                    _ => return Err(EngineError::bad(format!("{op}: not an array"))),
                }
            }
            if op == "$setUnion" {
                out.sort();
                out.dedup();
            }
            Value::Array(out)
        }
        "$setIntersection" | "$setDifference" => {
            let a = args(arg, root, vars)?;
            let x = a.first().and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let y = a.get(1).and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let mut out: Vec<Value> = x.into_iter().filter(|e| y.contains(e) == (op == "$setIntersection")).collect();
            out.sort();
            out.dedup();
            Value::Array(out)
        }
        "$slice" => {
            let a = args(arg, root, vars)?;
            let arr = a[0].as_array().cloned().unwrap_or_default();
            let (skip, n) = if a.len() >= 3 {
                (a[1].as_i64().unwrap_or(0), a[2].as_i64().unwrap_or(i64::MAX))
            } else {
                let n = a.get(1).and_then(|v| v.as_i64()).unwrap_or(i64::MAX);
                if n < 0 {
                    ((arr.len() as i64 + n).max(0), -n)
                } else {
                    (0, n)
                }
            };
            let skip = if skip < 0 { (arr.len() as i64 + skip).max(0) } else { skip } as usize;
            Value::Array(arr.into_iter().skip(skip).take(n.max(0) as usize).collect())
        }
        "$filter" | "$map" => {
            let m = arg.as_map().ok_or_else(|| EngineError::bad(format!("{op} form")))?;
            let input = eval(m.get("input").ok_or_else(|| EngineError::bad("input"))?, root, vars)?;
            let Value::Array(arr) = input else { return Ok(Value::Null) };
            let name = m.get("as").and_then(|v| v.as_str()).unwrap_or("this").to_string();
            let body = m.get(if op == "$filter" { "cond" } else { "in" }).ok_or_else(|| EngineError::bad("body"))?;
            let mut out = Vec::new();
            let mut v2 = vars.clone();
            for el in arr {
                v2.insert(name.clone(), el.clone());
                let r = eval(body, root, &v2)?;
                if op == "$filter" {
                    if r.truthy() {
                        out.push(el);
                    }
                } else {
                    out.push(r);
                }
            }
            Value::Array(out)
        }
        "$reduce" => {
            let m = arg.as_map().ok_or_else(|| EngineError::bad("$reduce form"))?;
            let input = eval(m.get("input").ok_or_else(|| EngineError::bad("input"))?, root, vars)?;
            let Value::Array(arr) = input else { return Ok(Value::Null) };
            let mut acc = eval(m.get("initialValue").ok_or_else(|| EngineError::bad("initialValue"))?, root, vars)?;
            let body = m.get("in").ok_or_else(|| EngineError::bad("in"))?;
            let mut v2 = vars.clone();
            for el in arr {
                v2.insert("value".into(), acc);
                v2.insert("this".into(), el);
                acc = eval(body, root, &v2)?;
            }
            acc
        }
        "$range" => {
            let a = args(arg, root, vars)?;
            let start = a[0].as_i64().unwrap_or(0);
            let end = a.get(1).and_then(|v| v.as_i64()).unwrap_or(0);
            let step = a.get(2).and_then(|v| v.as_i64()).unwrap_or(1);
            if step == 0 {
                return Err(EngineError::bad("$range step 0"));
            }
            let mut out = Vec::new();
            let mut i = start;
            while (step > 0 && i < end) || (step < 0 && i > end) {
                out.push(Value::Int(i));
                i += step;
                if out.len() > 1_000_000 {
                    break;
                }
            }
            Value::Array(out)
        }
        "$zip" => {
            let m = arg.as_map().ok_or_else(|| EngineError::bad("$zip form"))?;
            let inputs = eval(m.get("inputs").ok_or_else(|| EngineError::bad("inputs"))?, root, vars)?;
            let arrays: Vec<Vec<Value>> =
                inputs.as_array().cloned().unwrap_or_default().into_iter().map(|a| a.as_array().cloned().unwrap_or_default()).collect();
            let n = arrays.iter().map(|a| a.len()).min().unwrap_or(0);
            Value::Array((0..n).map(|i| Value::Array(arrays.iter().map(|a| a[i].clone()).collect())).collect())
        }
        // ---- objects
        "$objectToArray" => {
            let v = args(arg, root, vars)?.into_iter().next().unwrap_or(Value::Null);
            match v {
                Value::Map(m) => {
                    Value::Array(m.into_iter().map(|(k, v)| Value::Map(Document::from([("k".to_string(), Value::Text(k)), ("v".to_string(), v)]))).collect())
                }
                _ => Value::Null,
            }
        }
        "$arrayToObject" => {
            let v = args(arg, root, vars)?.into_iter().next().unwrap_or(Value::Null);
            let mut out = Document::new();
            if let Value::Array(a) = v {
                for el in a {
                    match el {
                        Value::Map(m) => {
                            if let (Some(Value::Text(k)), Some(v)) = (m.get("k"), m.get("v")) {
                                out.insert(k.clone(), v.clone());
                            }
                        }
                        Value::Array(p) if p.len() == 2 => {
                            if let Value::Text(k) = &p[0] {
                                out.insert(k.clone(), p[1].clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
            Value::Map(out)
        }
        "$mergeObjects" => {
            let mut out = Document::new();
            for v in args(arg, root, vars)? {
                if let Value::Map(m) = v {
                    out.extend(m);
                }
            }
            Value::Map(out)
        }
        "$getField" => {
            let m = arg.as_map().ok_or_else(|| EngineError::bad("$getField form"))?;
            let input = match m.get("input") {
                Some(i) => eval(i, root, vars)?,
                None => root.clone(),
            };
            let field = to_string(&eval(m.get("field").ok_or_else(|| EngineError::bad("field"))?, root, vars)?);
            input.as_map().and_then(|m| m.get(&field)).cloned().unwrap_or(Value::Null)
        }
        // ---- dates
        "$year" | "$month" | "$dayOfMonth" | "$hour" | "$minute" | "$second" | "$dayOfWeek" | "$millisecond" => {
            let v = args(arg, root, vars)?.into_iter().next().unwrap_or(Value::Null);
            let Value::Timestamp(ns) = v else { return Ok(Value::Null) };
            let s = time::format_rfc3339(ns);
            let part = |a: usize, b: usize| s[a..b].parse::<i64>().unwrap_or(0);
            match op {
                "$year" => Value::Int(part(0, 4)),
                "$month" => Value::Int(part(5, 7)),
                "$dayOfMonth" => Value::Int(part(8, 10)),
                "$hour" => Value::Int(part(11, 13)),
                "$minute" => Value::Int(part(14, 16)),
                "$second" => Value::Int(part(17, 19)),
                "$millisecond" => Value::Int((ns.rem_euclid(1_000_000_000)) / 1_000_000),
                _ => Value::Int((ns.div_euclid(86_400_000_000_000) + 4).rem_euclid(7) + 1), // 1 = Sunday
            }
        }
        "$dateTrunc" => {
            let m = arg.as_map().ok_or_else(|| EngineError::bad("$dateTrunc form"))?;
            let d = eval(m.get("date").ok_or_else(|| EngineError::bad("date"))?, root, vars)?;
            let Value::Timestamp(ns) = d else { return Ok(Value::Null) };
            let unit = m.get("unit").map(to_string).unwrap_or_else(|| "day".into());
            let bs = m.get("binSize").and_then(|b| b.as_i64()).unwrap_or(1).max(1);
            Value::Timestamp(time::bucket(ns, unit_ns(&unit)? * bs))
        }
        "$dateAdd" | "$dateSubtract" => {
            let m = arg.as_map().ok_or_else(|| EngineError::bad(format!("{op} form")))?;
            let d = eval(m.get("startDate").ok_or_else(|| EngineError::bad("startDate"))?, root, vars)?;
            let Value::Timestamp(ns) = d else { return Ok(Value::Null) };
            let unit = m.get("unit").map(to_string).unwrap_or_else(|| "day".into());
            let amount = eval(m.get("amount").ok_or_else(|| EngineError::bad("amount"))?, root, vars)?.as_i64().unwrap_or(0);
            let delta = unit_ns(&unit)? * amount;
            Value::Timestamp(if op == "$dateAdd" { ns + delta } else { ns - delta })
        }
        "$dateDiff" => {
            let m = arg.as_map().ok_or_else(|| EngineError::bad("$dateDiff form"))?;
            let a = eval(m.get("startDate").ok_or_else(|| EngineError::bad("startDate"))?, root, vars)?;
            let b = eval(m.get("endDate").ok_or_else(|| EngineError::bad("endDate"))?, root, vars)?;
            let unit = m.get("unit").map(to_string).unwrap_or_else(|| "day".into());
            match (a, b) {
                (Value::Timestamp(x), Value::Timestamp(y)) => Value::Int((y - x) / unit_ns(&unit)?),
                _ => Value::Null,
            }
        }
        "$dateToString" => {
            let m = arg.as_map().ok_or_else(|| EngineError::bad("$dateToString form"))?;
            let d = eval(m.get("date").ok_or_else(|| EngineError::bad("date"))?, root, vars)?;
            match d {
                Value::Timestamp(ns) => Value::Text(time::format_rfc3339(ns)),
                _ => Value::Null,
            }
        }
        // ---- vectors
        "$vectorDistance" | "$cosineSimilarity" | "$dotProduct" => {
            let a = args(arg, root, vars)?;
            let (Some(x), Some(y)) = (a.first().and_then(|v| v.to_vector()), a.get(1).and_then(|v| v.to_vector())) else {
                return Ok(Value::Null);
            };
            if x.len() != y.len() {
                return Err(EngineError::bad("vector dimension mismatch"));
            }
            let metric = match op {
                "$cosineSimilarity" => "cosine",
                "$dotProduct" => "dot",
                _ => a.get(2).and_then(|v| v.as_str()).unwrap_or("l2"),
            };
            let d = crate::hnsw::distance(metric, &x, &y);
            Value::Float(match op {
                "$cosineSimilarity" => 1.0 - d as f64,
                "$dotProduct" => -(d as f64),
                _ => d as f64,
            })
        }
        "$rand" => Value::Float(crate::hnsw::rand_unit()),
        other => return Err(EngineError::Unsupported(format!("expression operator {other}"))),
    })
}

/// Field reference semantics: descending through an array with a field
/// segment maps over its elements (`$items.sku` → `["a", "b"]`), as in
/// aggregation expressions. Missing paths resolve to `Null`.
pub fn resolve_field(root: &Value, path: &Path) -> Value {
    fn walk(segs: &[mmdb_types::path::Seg], cur: &Value) -> Option<Value> {
        use mmdb_types::path::Seg;
        if segs.is_empty() {
            return Some(cur.clone());
        }
        match (&segs[0], cur) {
            (Seg::Field(f), Value::Map(m)) => walk(&segs[1..], m.get(f)?),
            (Seg::Index(i), Value::Array(a)) => walk(&segs[1..], a.get(*i)?),
            (Seg::Field(_), Value::Array(a)) => Some(Value::Array(a.iter().filter_map(|el| walk(segs, el)).collect())),
            _ => None,
        }
    }
    walk(&path.0, root).unwrap_or(Value::Null)
}

pub fn unit_ns(unit: &str) -> Result<i64> {
    Ok(match unit {
        "millisecond" | "ms" => 1_000_000,
        "second" | "s" => 1_000_000_000,
        "minute" | "m" => 60_000_000_000,
        "hour" | "h" => 3_600_000_000_000,
        "day" | "d" => 86_400_000_000_000,
        "week" | "w" => 7 * 86_400_000_000_000,
        "month" => 30 * 86_400_000_000_000,
        "quarter" => 91 * 86_400_000_000_000,
        "year" | "y" => 365 * 86_400_000_000_000,
        other => return time::parse_duration(other).map_err(Into::into),
    })
}

pub fn to_string(v: &Value) -> String {
    match v {
        Value::Text(s) => s.clone(),
        Value::Null => String::new(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Timestamp(t) => time::format_rfc3339(*t),
        other => json::to_string(other),
    }
}

thread_local! {
    static REGEX_CACHE: std::cell::RefCell<HashMap<String, regex_lite::Regex>> = std::cell::RefCell::new(HashMap::new());
}

pub fn regex_match(pattern: &str, options: &str, input: &str) -> Result<bool> {
    let key = format!("{options}\u{0}{pattern}");
    REGEX_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if !c.contains_key(&key) {
            let mut p = String::new();
            let mut flags = String::new();
            if options.contains('i') {
                flags.push('i');
            }
            if options.contains('m') {
                flags.push('m');
            }
            if options.contains('s') {
                flags.push('s');
            }
            if !flags.is_empty() {
                p.push_str(&format!("(?{flags})"));
            }
            p.push_str(pattern);
            let re = regex_lite::Regex::new(&p).map_err(|e| EngineError::bad(format!("bad regex: {e}")))?;
            if c.len() > 512 {
                c.clear();
            }
            c.insert(key.clone(), re);
        }
        Ok(c.get(&key).unwrap().is_match(input))
    })
}

/// True when a value is an expression that must be evaluated (contains a
/// `$` reference or operator), as opposed to a plain literal.
pub fn is_expression(v: &Value) -> bool {
    match v {
        Value::Text(s) => s.starts_with('$'),
        Value::Map(m) => m.keys().any(|k| k.starts_with('$')) || m.values().any(is_expression),
        Value::Array(a) => a.iter().any(is_expression),
        _ => false,
    }
}

#[allow(dead_code)]
fn _tag(_: TypeTag) {}

#[cfg(test)]
mod tests {
    use super::*;
    use mmdb_types::{doc, json};
    fn ev(e: &str, d: &str) -> Value {
        let expr = json::parse(e).unwrap();
        let root = json::parse(d).unwrap();
        eval(&expr, &root, &Vars::new()).unwrap()
    }
    #[test]
    fn exprs() {
        assert_eq!(ev(r#"{"$add": ["$a", 2]}"#, r#"{"a": 3}"#), Value::Int(5));
        assert_eq!(ev(r#"{"$concat": ["$name", "-", {"$toString": "$n"}]}"#, r#"{"name": "x", "n": 7}"#), Value::Text("x-7".into()));
        assert_eq!(ev(r#"{"$cond": [{"$gt": ["$a", 1]}, "big", "small"]}"#, r#"{"a": 3}"#), Value::Text("big".into()));
        assert_eq!(ev(r#"{"$size": {"$filter": {"input": "$xs", "as": "x", "cond": {"$gte": ["$$x", 2]}}}}"#, r#"{"xs": [1,2,3]}"#), Value::Int(2));
        assert_eq!(ev(r#"{"$year": {"$toDate": "2026-12-22T10:00:00Z"}}"#, "{}"), Value::Int(2026));
        let _ = doc! {"a" => 1i64};
    }
}
