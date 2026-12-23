//! A pragmatic JSON Schema subset validator over `Value`s:
//! type, properties, required, additionalProperties, items, minItems,
//! maxItems, enum, const, minimum, maximum, exclusiveMinimum/Maximum,
//! minLength, maxLength, pattern, anyOf, allOf, oneOf, not, nullable.

use mmdb_types::{json, TypeTag, Value};
use serde_json::Value as J;

pub fn validate(schema: &J, v: &Value) -> Vec<String> {
    let mut errs = Vec::new();
    check(schema, v, "$", &mut errs);
    errs
}

fn type_matches(t: &str, v: &Value) -> bool {
    match t {
        "object" => matches!(v, Value::Map(_)),
        "array" => matches!(v, Value::Array(_)),
        "string" => matches!(v, Value::Text(_)),
        "number" => v.is_numeric(),
        "integer" => matches!(v, Value::Int(_)) || matches!(v, Value::Float(f) if f.fract() == 0.0),
        "boolean" => matches!(v, Value::Bool(_)),
        "null" => matches!(v, Value::Null),
        other => TypeTag::parse(other).map(|t| t == v.type_tag()).unwrap_or(false),
    }
}

fn check(schema: &J, v: &Value, path: &str, errs: &mut Vec<String>) {
    let J::Object(s) = schema else {
        if schema == &J::Bool(false) {
            errs.push(format!("{path}: schema forbids any value"));
        }
        return;
    };
    if s.get("nullable") == Some(&J::Bool(true)) && v.is_null() {
        return;
    }
    if let Some(t) = s.get("type") {
        let ok = match t {
            J::String(t) => type_matches(t, v),
            J::Array(ts) => ts.iter().any(|t| t.as_str().map(|t| type_matches(t, v)).unwrap_or(false)),
            _ => true,
        };
        if !ok {
            errs.push(format!("{path}: expected type {t}, found {}", v.type_tag().name()));
            return;
        }
    }
    if let Some(J::Array(en)) = s.get("enum") {
        let jv = json::to_json(v);
        if !en.contains(&jv) {
            errs.push(format!("{path}: value not in enum"));
        }
    }
    if let Some(c) = s.get("const") {
        if json::to_json(v) != *c {
            errs.push(format!("{path}: value does not equal const"));
        }
    }
    if let Some(f) = v.as_f64() {
        if let Some(m) = s.get("minimum").and_then(|m| m.as_f64()) {
            if f < m {
                errs.push(format!("{path}: {f} < minimum {m}"));
            }
        }
        if let Some(m) = s.get("maximum").and_then(|m| m.as_f64()) {
            if f > m {
                errs.push(format!("{path}: {f} > maximum {m}"));
            }
        }
        if let Some(m) = s.get("exclusiveMinimum").and_then(|m| m.as_f64()) {
            if f <= m {
                errs.push(format!("{path}: {f} <= exclusiveMinimum {m}"));
            }
        }
        if let Some(m) = s.get("exclusiveMaximum").and_then(|m| m.as_f64()) {
            if f >= m {
                errs.push(format!("{path}: {f} >= exclusiveMaximum {m}"));
            }
        }
    }
    if let Value::Text(t) = v {
        let n = t.chars().count();
        if let Some(m) = s.get("minLength").and_then(|m| m.as_u64()) {
            if (n as u64) < m {
                errs.push(format!("{path}: length {n} < minLength {m}"));
            }
        }
        if let Some(m) = s.get("maxLength").and_then(|m| m.as_u64()) {
            if (n as u64) > m {
                errs.push(format!("{path}: length {n} > maxLength {m}"));
            }
        }
        if let Some(p) = s.get("pattern").and_then(|p| p.as_str()) {
            match regex_lite::Regex::new(p) {
                Ok(re) => {
                    if !re.is_match(t) {
                        errs.push(format!("{path}: does not match pattern {p}"));
                    }
                }
                Err(e) => errs.push(format!("{path}: bad pattern: {e}")),
            }
        }
    }
    if let Value::Array(a) = v {
        if let Some(m) = s.get("minItems").and_then(|m| m.as_u64()) {
            if (a.len() as u64) < m {
                errs.push(format!("{path}: {} items < minItems {m}", a.len()));
            }
        }
        if let Some(m) = s.get("maxItems").and_then(|m| m.as_u64()) {
            if (a.len() as u64) > m {
                errs.push(format!("{path}: {} items > maxItems {m}", a.len()));
            }
        }
        if let Some(items) = s.get("items") {
            for (i, el) in a.iter().enumerate() {
                check(items, el, &format!("{path}[{i}]"), errs);
            }
        }
        if s.get("uniqueItems") == Some(&J::Bool(true)) {
            let mut seen = std::collections::BTreeSet::new();
            for el in a {
                if !seen.insert(el.clone()) {
                    errs.push(format!("{path}: items are not unique"));
                    break;
                }
            }
        }
    }
    if let Value::Map(m) = v {
        if let Some(J::Array(req)) = s.get("required") {
            for r in req {
                if let Some(r) = r.as_str() {
                    if !m.contains_key(r) {
                        errs.push(format!("{path}: missing required field '{r}'"));
                    }
                }
            }
        }
        let props = s.get("properties").and_then(|p| p.as_object());
        if let Some(props) = props {
            for (k, sub) in props {
                if let Some(child) = m.get(k) {
                    check(sub, child, &format!("{path}.{k}"), errs);
                }
            }
        }
        match s.get("additionalProperties") {
            Some(J::Bool(false)) => {
                for k in m.keys() {
                    if !props.map(|p| p.contains_key(k)).unwrap_or(false) && k != "_id" {
                        errs.push(format!("{path}: additional property '{k}' not allowed"));
                    }
                }
            }
            Some(sub @ J::Object(_)) => {
                for (k, child) in m {
                    if !props.map(|p| p.contains_key(k)).unwrap_or(false) {
                        check(sub, child, &format!("{path}.{k}"), errs);
                    }
                }
            }
            _ => {}
        }
        if let Some(m2) = s.get("minProperties").and_then(|m| m.as_u64()) {
            if (m.len() as u64) < m2 {
                errs.push(format!("{path}: fewer than {m2} properties"));
            }
        }
    }
    if let Some(J::Array(subs)) = s.get("allOf") {
        for sub in subs {
            check(sub, v, path, errs);
        }
    }
    if let Some(J::Array(subs)) = s.get("anyOf") {
        if !subs.iter().any(|sub| validate(sub, v).is_empty()) {
            errs.push(format!("{path}: matches none of anyOf"));
        }
    }
    if let Some(J::Array(subs)) = s.get("oneOf") {
        let n = subs.iter().filter(|sub| validate(sub, v).is_empty()).count();
        if n != 1 {
            errs.push(format!("{path}: matches {n} of oneOf, expected exactly 1"));
        }
    }
    if let Some(sub) = s.get("not") {
        if validate(sub, v).is_empty() {
            errs.push(format!("{path}: matches forbidden schema"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmdb_types::doc;
    #[test]
    fn basics() {
        let s: J = serde_json::json!({"type":"object","required":["name"],"properties":{"name":{"type":"string","minLength":1},"age":{"type":"integer","minimum":0},"tags":{"type":"array","items":{"type":"string"}}},"additionalProperties":false});
        let ok = Value::Map(doc! {"name" => "x", "age" => 3i64, "tags" => Value::Array(vec!["a".into()])});
        assert!(validate(&s, &ok).is_empty());
        let bad = Value::Map(doc! {"age" => -1i64, "zzz" => 1i64, "tags" => Value::Array(vec![1i64.into()])});
        let errs = validate(&s, &bad);
        assert_eq!(errs.len(), 4, "{errs:?}");
    }
}
