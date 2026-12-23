//! Update operators applied to a document in place.

use mmdb_types::value::compare;
use mmdb_types::{time, Document, Path, Value};

use crate::error::{EngineError, Result};
use crate::expr::{self, Vars};

/// Is this an update document (operators) rather than a replacement?
pub fn is_operator_update(u: &Document) -> bool {
    !u.is_empty() && u.keys().all(|k| k.starts_with('$'))
}

/// Apply an update. `root` must be a map. Returns the list of
/// `(path, new value or None for unset)` leaf changes, used by CRDT ops.
pub fn apply(root: &mut Value, update: &Document) -> Result<Vec<(String, Option<Value>)>> {
    let mut changes = Vec::new();
    let snapshot = root.clone();
    for (op, arg) in update {
        let fields = arg.as_map().ok_or_else(|| EngineError::bad(format!("{op} needs a document")))?;
        for (path_s, v) in fields {
            if path_s == "_id" && op != "$setOnInsert" {
                return Err(EngineError::bad("cannot modify _id"));
            }
            let path = Path::parse(path_s)?;
            match op.as_str() {
                "$set" => {
                    let nv = if expr::is_expression(v) && matches!(v, Value::Map(_)) { expr::eval(v, &snapshot, &Vars::new())? } else { v.clone() };
                    path.set(root, nv.clone())?;
                    changes.push((path_s.clone(), Some(nv)));
                }
                "$setOnInsert" => {} // handled by the caller on insert
                "$unset" => {
                    if path.remove(root).is_some() {
                        changes.push((path_s.clone(), None));
                    }
                }
                "$inc" | "$mul" => {
                    let delta = v.as_f64().ok_or_else(|| EngineError::bad(format!("{op} needs a number")))?;
                    let cur = path.get(root).cloned().unwrap_or(Value::Int(0));
                    let nv = match (&cur, v) {
                        (Value::Int(a), Value::Int(b)) => Value::Int(if op == "$inc" { a + b } else { a * b }),
                        (Value::Null, _) => v.clone(),
                        _ => {
                            let a = cur.as_f64().ok_or_else(|| EngineError::bad(format!("{op} on non-numeric field {path_s}")))?;
                            Value::Float(if op == "$inc" { a + delta } else { a * delta })
                        }
                    };
                    path.set(root, nv.clone())?;
                    changes.push((path_s.clone(), Some(nv)));
                }
                "$min" | "$max" => {
                    let cur = path.get(root).cloned();
                    let replace = match &cur {
                        None => true,
                        Some(c) => {
                            let o = compare(v, c);
                            (op == "$min" && o == std::cmp::Ordering::Less) || (op == "$max" && o == std::cmp::Ordering::Greater)
                        }
                    };
                    if replace {
                        path.set(root, v.clone())?;
                        changes.push((path_s.clone(), Some(v.clone())));
                    }
                }
                "$rename" => {
                    let new_name = v.as_str().ok_or_else(|| EngineError::bad("$rename needs a string"))?;
                    if let Some(val) = path.remove(root) {
                        Path::parse(new_name)?.set(root, val.clone())?;
                        changes.push((path_s.clone(), None));
                        changes.push((new_name.to_string(), Some(val)));
                    }
                }
                "$currentDate" => {
                    let nv = Value::Timestamp(time::now_nanos());
                    path.set(root, nv.clone())?;
                    changes.push((path_s.clone(), Some(nv)));
                }
                "$push" | "$addToSet" => {
                    let mut arr = match path.get(root) {
                        Some(Value::Array(a)) => a.clone(),
                        None | Some(Value::Null) => Vec::new(),
                        Some(_) => return Err(EngineError::bad(format!("{op}: {path_s} is not an array"))),
                    };
                    let (items, position, slice, sort) = match v {
                        Value::Map(m) if m.contains_key("$each") => (
                            m.get("$each").and_then(|e| e.as_array()).cloned().ok_or_else(|| EngineError::bad("$each needs an array"))?,
                            m.get("$position").and_then(|p| p.as_i64()),
                            m.get("$slice").and_then(|p| p.as_i64()),
                            m.get("$sort").cloned(),
                        ),
                        other => (vec![other.clone()], None, None, None),
                    };
                    for (i, it) in items.into_iter().enumerate() {
                        if op == "$addToSet" && arr.iter().any(|e| compare(e, &it) == std::cmp::Ordering::Equal) {
                            continue;
                        }
                        match position {
                            Some(p) => {
                                let idx = (if p < 0 { arr.len() as i64 + p } else { p }).clamp(0, arr.len() as i64) as usize + i;
                                arr.insert(idx.min(arr.len()), it);
                            }
                            None => arr.push(it),
                        }
                    }
                    if let Some(s) = sort {
                        sort_array(&mut arr, &s)?;
                    }
                    if let Some(n) = slice {
                        if n >= 0 {
                            arr.truncate(n as usize);
                        } else {
                            let keep = (-n) as usize;
                            if arr.len() > keep {
                                arr.drain(..arr.len() - keep);
                            }
                        }
                    }
                    let nv = Value::Array(arr);
                    path.set(root, nv.clone())?;
                    changes.push((path_s.clone(), Some(nv)));
                }
                "$pop" => {
                    if let Some(Value::Array(a)) = path.get_mut(root) {
                        if v.as_i64().unwrap_or(1) < 0 {
                            if !a.is_empty() {
                                a.remove(0);
                            }
                        } else {
                            a.pop();
                        }
                        let nv = Value::Array(a.clone());
                        changes.push((path_s.clone(), Some(nv)));
                    }
                }
                "$pull" | "$pullAll" => {
                    if let Some(Value::Array(a)) = path.get_mut(root) {
                        let before = a.len();
                        if op == "$pullAll" {
                            let targets = v.as_array().ok_or_else(|| EngineError::bad("$pullAll needs an array"))?;
                            a.retain(|e| !targets.iter().any(|t| compare(t, e) == std::cmp::Ordering::Equal));
                        } else if let Value::Map(cond) = v {
                            let is_op = cond.keys().all(|k| k.starts_with('$'));
                            let mut keep = Vec::new();
                            for e in a.iter() {
                                let m = if is_op {
                                    crate::filter::matches(&Document::from([("$".to_string(), Value::Null)]), e).unwrap_or(false) || pull_matches_op(e, cond)?
                                } else {
                                    crate::filter::matches(cond, e)?
                                };
                                if !m {
                                    keep.push(e.clone());
                                }
                            }
                            *a = keep;
                        } else {
                            a.retain(|e| compare(e, v) != std::cmp::Ordering::Equal);
                        }
                        if a.len() != before {
                            let nv = Value::Array(a.clone());
                            changes.push((path_s.clone(), Some(nv)));
                        }
                    }
                }
                "$bit" => return Err(EngineError::Unsupported("$bit".into())),
                other => return Err(EngineError::Unsupported(format!("update operator {other}"))),
            }
        }
    }
    Ok(changes)
}

fn pull_matches_op(e: &Value, cond: &Document) -> Result<bool> {
    // `{$pull: {scores: {$gte: 6}}}`: the element itself is compared.
    let wrapper = Document::from([("v".to_string(), Value::Map(cond.clone()))]);
    let probe = Value::Map(Document::from([("v".to_string(), e.clone())]));
    crate::filter::matches(&wrapper, &probe)
}

fn sort_array(arr: &mut [Value], spec: &Value) -> Result<()> {
    match spec {
        Value::Int(d) => {
            arr.sort_by(|a, b| if *d < 0 { compare(b, a) } else { compare(a, b) });
        }
        Value::Map(m) => {
            let keys: Vec<(Path, bool)> = m.iter().map(|(k, v)| Ok((Path::parse(k)?, v.as_i64().unwrap_or(1) < 0))).collect::<Result<_>>()?;
            arr.sort_by(|a, b| {
                for (p, desc) in &keys {
                    let (x, y) = (p.get(a).unwrap_or(&Value::Null), p.get(b).unwrap_or(&Value::Null));
                    let c = if *desc { compare(y, x) } else { compare(x, y) };
                    if c != std::cmp::Ordering::Equal {
                        return c;
                    }
                }
                std::cmp::Ordering::Equal
            });
        }
        _ => return Err(EngineError::bad("$sort spec")),
    }
    Ok(())
}

/// Apply `$setOnInsert` fields (only on insert/upsert creation).
pub fn apply_set_on_insert(root: &mut Value, update: &Document) -> Result<()> {
    if let Some(Value::Map(fields)) = update.get("$setOnInsert") {
        for (p, v) in fields {
            Path::parse(p)?.set(root, v.clone())?;
        }
    }
    Ok(())
}

/// Build the document an upsert creates when nothing matched: equality
/// fields of the filter become initial values.
pub fn seed_from_filter(filter: &Document) -> Document {
    let mut d = Document::new();
    for (k, v) in filter {
        if k.starts_with('$') {
            if k == "$and" {
                if let Some(parts) = v.as_array() {
                    for p in parts {
                        if let Some(m) = p.as_map() {
                            d.extend(seed_from_filter(m));
                        }
                    }
                }
            }
            continue;
        }
        match v {
            Value::Map(m) if m.keys().any(|k| k.starts_with('$')) => {
                if let Some(eq) = m.get("$eq") {
                    let _ = Path::parse(k).map(|p| {
                        let mut root = Value::Map(std::mem::take(&mut d));
                        let _ = p.set(&mut root, eq.clone());
                        if let Value::Map(m) = root {
                            d = m;
                        }
                    });
                }
            }
            other => {
                if let Ok(p) = Path::parse(k) {
                    let mut root = Value::Map(std::mem::take(&mut d));
                    let _ = p.set(&mut root, other.clone());
                    if let Value::Map(m) = root {
                        d = m;
                    }
                }
            }
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmdb_types::json;
    #[test]
    fn ops() {
        let mut d = json::parse(r#"{"a": 1, "arr": [1,2,3], "s": {"x": 1}}"#).unwrap();
        let u = json::parse_document(r#"{"$inc": {"a": 2, "n": 5}, "$set": {"s.y": "z"}, "$push": {"arr": {"$each": [4,5], "$slice": -3}}, "$unset": {"s.x": ""}, "$addToSet": {"tags": "t"}}"#).unwrap();
        apply(&mut d, &u).unwrap();
        assert_eq!(json::to_string(&d), r#"{"a":3,"arr":[3,4,5],"n":5,"s":{"y":"z"},"tags":["t"]}"#);
        let u = json::parse_document(r#"{"$pull": {"arr": {"$gte": 4}}, "$rename": {"n": "m"}}"#).unwrap();
        apply(&mut d, &u).unwrap();
        assert_eq!(json::to_string(&d), r#"{"a":3,"arr":[3],"m":5,"s":{"y":"z"},"tags":["t"]}"#);
    }
}
