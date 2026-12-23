//! Filter documents: `{ path: value | {$op: arg}, $and/$or/$nor/$not, $expr, ... }`.

use std::cmp::Ordering;

use mmdb_types::value::compare;
use mmdb_types::{json, time, Document, Geometry, Path, TypeTag, Value};

use crate::error::{EngineError, Result};
use crate::expr::{self, Vars};
use crate::text::TextQuery;

/// Does `doc` match `filter`?
pub fn matches(filter: &Document, doc: &Value) -> Result<bool> {
    for (k, v) in filter {
        if !match_clause(k, v, doc)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn match_clause(k: &str, v: &Value, doc: &Value) -> Result<bool> {
    match k {
        "$and" => {
            for f in sub_filters(v, "$and")? {
                if !matches(f, doc)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        "$or" => {
            for f in sub_filters(v, "$or")? {
                if matches(f, doc)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        "$nor" => {
            for f in sub_filters(v, "$nor")? {
                if matches(f, doc)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        "$not" => Ok(!matches(v.as_map().ok_or_else(|| EngineError::bad("$not needs a document"))?, doc)?),
        "$expr" => Ok(expr::eval(v, doc, &Vars::new())?.truthy()),
        "$text" => {
            let q = text_query_of(v)?;
            Ok(q.matches_text(&crate::text::all_text(doc)))
        }
        "$jsonSchema" => {
            let schema = json::to_json(v);
            Ok(crate::schema::validate(&schema, doc).is_empty())
        }
        "$comment" => Ok(true),
        _ if k.starts_with('$') => Err(EngineError::Unsupported(format!("filter operator {k}"))),
        path => {
            let p = Path::parse(path)?;
            let mut vals = Vec::new();
            p.get_all(doc, &mut vals);
            match_path(&vals, v)
        }
    }
}

fn sub_filters<'a>(v: &'a Value, op: &str) -> Result<Vec<&'a Document>> {
    v.as_array()
        .ok_or_else(|| EngineError::bad(format!("{op} needs an array")))?
        .iter()
        .map(|f| f.as_map().ok_or_else(|| EngineError::bad(format!("{op} items must be documents"))))
        .collect()
}

pub fn text_query_of(v: &Value) -> Result<TextQuery> {
    Ok(match v {
        Value::Text(s) => TextQuery::parse(s),
        Value::Map(m) => {
            TextQuery::parse(m.get("$search").or_else(|| m.get("query")).and_then(|s| s.as_str()).ok_or_else(|| EngineError::bad("$text needs $search"))?)
        }
        _ => return Err(EngineError::bad("$text form")),
    })
}

/// Is `cond` an operator document like `{"$gt": 1}`?
fn is_operator_doc(cond: &Value) -> bool {
    matches!(cond, Value::Map(m) if !m.is_empty() && m.keys().all(|k| k.starts_with('$')))
}

/// `vals` are the values found at the path (multikey). An empty list means
/// the path is missing.
fn match_path(vals: &[&Value], cond: &Value) -> Result<bool> {
    if !is_operator_doc(cond) {
        return Ok(equals_any(vals, cond));
    }
    let ops = cond.as_map().unwrap();
    for (op, arg) in ops {
        if !match_op(vals, op, arg, ops)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Equality with Mongo semantics: matches the value itself or any array element.
fn equals_any(vals: &[&Value], target: &Value) -> bool {
    if target.is_null() && vals.is_empty() {
        return true;
    }
    for v in vals {
        if compare(v, target) == Ordering::Equal {
            return true;
        }
        if let Value::Array(a) = v {
            if a.iter().any(|e| compare(e, target) == Ordering::Equal) {
                return true;
            }
        }
    }
    false
}

/// Expand arrays one level so comparisons see elements too.
fn leaves<'a>(vals: &[&'a Value]) -> Vec<&'a Value> {
    let mut out = Vec::new();
    for v in vals {
        out.push(*v);
        if let Value::Array(a) = v {
            out.extend(a.iter());
        }
    }
    out
}

fn same_class(a: &Value, b: &Value) -> bool {
    use TypeTag::*;
    match (a.type_tag(), b.type_tag()) {
        (Int, Float) | (Float, Int) => true,
        (x, y) => x == y,
    }
}

fn match_op(vals: &[&Value], op: &str, arg: &Value, all: &Document) -> Result<bool> {
    Ok(match op {
        "$eq" => equals_any(vals, arg),
        "$ne" => !equals_any(vals, arg),
        "$gt" | "$gte" | "$lt" | "$lte" => leaves(vals).into_iter().any(|v| {
            same_class(v, arg)
                && matches!(
                    (op, compare(v, arg)),
                    ("$gt", Ordering::Greater)
                        | ("$gte", Ordering::Greater | Ordering::Equal)
                        | ("$lt", Ordering::Less)
                        | ("$lte", Ordering::Less | Ordering::Equal)
                )
        }),
        "$in" => {
            let arr = arg.as_array().ok_or_else(|| EngineError::bad("$in needs an array"))?;
            arr.iter().any(|t| {
                equals_any(vals, t)
                    || (matches!(t, Value::Map(m) if m.contains_key("$regex"))
                        && match_op(vals, "$regex", m_get(t, "$regex"), t.as_map().unwrap()).unwrap_or(false))
            })
        }
        "$nin" => !match_op(vals, "$in", arg, all)?,
        "$exists" => {
            let want = arg.truthy();
            (!vals.is_empty()) == want
        }
        "$type" => {
            let wanted: Vec<TypeTag> = match arg {
                Value::Array(a) => a.iter().filter_map(|t| t.as_str().and_then(TypeTag::parse)).collect(),
                Value::Text(t) => TypeTag::parse(t).into_iter().collect(),
                _ => return Err(EngineError::bad("$type form")),
            };
            vals.iter().any(|v| wanted.contains(&v.type_tag()))
        }
        "$regex" => {
            let pat = match arg {
                Value::Text(s) => s.clone(),
                _ => return Err(EngineError::bad("$regex needs a string")),
            };
            let opts = all.get("$options").and_then(|o| o.as_str()).unwrap_or("");
            leaves(vals).into_iter().any(|v| v.as_str().map(|s| expr::regex_match(&pat, opts, s).unwrap_or(false)).unwrap_or(false))
        }
        "$options" => true,
        "$all" => {
            let arr = arg.as_array().ok_or_else(|| EngineError::bad("$all needs an array"))?;
            arr.iter().all(|t| equals_any(vals, t))
        }
        "$size" => {
            let n = arg.as_i64().ok_or_else(|| EngineError::bad("$size needs a number"))?;
            vals.iter().any(|v| v.as_array().map(|a| a.len() as i64 == n).unwrap_or(false))
        }
        "$elemMatch" => {
            let sub = arg.as_map().ok_or_else(|| EngineError::bad("$elemMatch needs a document"))?;
            let mut found = false;
            'outer: for v in vals {
                if let Value::Array(a) = v {
                    for el in a {
                        let ok = if is_operator_doc(arg) { match_path(&[el], arg)? } else { matches(sub, el)? };
                        if ok {
                            found = true;
                            break 'outer;
                        }
                    }
                }
            }
            found
        }
        "$mod" => {
            let a = arg.as_array().ok_or_else(|| EngineError::bad("$mod needs [divisor, remainder]"))?;
            let d = a.first().and_then(|v| v.as_i64()).ok_or_else(|| EngineError::bad("$mod divisor"))?;
            let r = a.get(1).and_then(|v| v.as_i64()).unwrap_or(0);
            if d == 0 {
                return Err(EngineError::bad("$mod by zero"));
            }
            leaves(vals).into_iter().any(|v| v.as_i64().map(|x| x % d == r).unwrap_or(false))
        }
        "$startsWith" | "$endsWith" | "$contains" => {
            let s = arg.as_str().ok_or_else(|| EngineError::bad(format!("{op} needs a string")))?;
            leaves(vals).into_iter().any(|v| {
                v.as_str()
                    .map(|t| match op {
                        "$startsWith" => t.starts_with(s),
                        "$endsWith" => t.ends_with(s),
                        _ => t.contains(s),
                    })
                    .unwrap_or(false)
            })
        }
        "$within" => {
            // time window: {ts: {$within: "24h"}} → ts >= now - 24h
            let d = match arg {
                Value::Text(s) => time::parse_duration(s)?,
                Value::Duration(d) => *d,
                other => return Err(EngineError::bad(format!("$within needs a duration, got {}", other.type_tag().name()))),
            };
            let floor = time::now_nanos() - d;
            leaves(vals).into_iter().any(|v| matches!(v, Value::Timestamp(t) if *t >= floor))
        }
        "$near" | "$nearSphere" => {
            let (center, max_d, min_d) = near_args(arg)?;
            leaves(vals).into_iter().any(|v| {
                geo_of(v)
                    .map(|g| {
                        let d = g.distance_m(center);
                        d <= max_d && d >= min_d
                    })
                    .unwrap_or(false)
            })
        }
        "$geoWithin" => {
            let shape = geo_shape_arg(arg)?;
            leaves(vals).into_iter().any(|v| geo_of(v).map(|g| shape.contains_point(g.centroid())).unwrap_or(false))
        }
        "$geoIntersects" => {
            let shape = geo_shape_arg(arg)?;
            leaves(vals).into_iter().any(|v| geo_of(v).map(|g| shape.intersects(&g)).unwrap_or(false))
        }
        "$not" => !match_path(vals, arg)?,
        other => return Err(EngineError::Unsupported(format!("filter operator {other}"))),
    })
}

fn m_get<'a>(v: &'a Value, k: &str) -> &'a Value {
    v.as_map().and_then(|m| m.get(k)).unwrap_or(&Value::Null)
}

/// Interpret a value as geometry: `$geo`, GeoJSON map, or `[lon, lat]`.
pub fn geo_of(v: &Value) -> Option<Geometry> {
    match v {
        Value::Geo(g) => Some(g.clone()),
        Value::Array(a) if a.len() == 2 => Some(Geometry::Point(a[0].as_f64()?, a[1].as_f64()?)),
        Value::Map(m) => {
            if let (Some(lon), Some(lat)) = (m.get("lon").or_else(|| m.get("lng")).or_else(|| m.get("longitude")), m.get("lat").or_else(|| m.get("latitude"))) {
                return Some(Geometry::Point(lon.as_f64()?, lat.as_f64()?));
            }
            json::geo_from_json(&json::to_json(v)).ok()
        }
        _ => None,
    }
}

/// `$near` argument: `{point|$geometry|center: ..., maxDistance: m, minDistance: m}`
/// or a bare point.
pub fn near_args(arg: &Value) -> Result<((f64, f64), f64, f64)> {
    if let Some(m) = arg.as_map() {
        let pt = m.get("point").or_else(|| m.get("$geometry")).or_else(|| m.get("center")).or_else(|| m.get("near"));
        if let Some(pt) = pt {
            let g = geo_of(pt).ok_or_else(|| EngineError::bad("$near: bad point"))?;
            let max_d = m.get("maxDistance").or_else(|| m.get("$maxDistance")).and_then(|d| d.as_f64()).unwrap_or(f64::INFINITY);
            let min_d = m.get("minDistance").or_else(|| m.get("$minDistance")).and_then(|d| d.as_f64()).unwrap_or(0.0);
            return Ok((g.centroid(), max_d, min_d));
        }
    }
    let g = geo_of(arg).ok_or_else(|| EngineError::bad("$near: bad argument"))?;
    Ok((g.centroid(), f64::INFINITY, 0.0))
}

pub fn geo_shape_arg(arg: &Value) -> Result<Geometry> {
    if let Some(m) = arg.as_map() {
        if let Some(g) = m.get("$geometry").or_else(|| m.get("geometry")) {
            return geo_of(g).ok_or_else(|| EngineError::bad("bad $geometry"));
        }
        if let Some(b) = m.get("$box").or_else(|| m.get("box")).and_then(|b| b.as_array()) {
            if b.len() == 2 {
                let p1 = geo_of(&b[0]).ok_or_else(|| EngineError::bad("bad $box"))?.centroid();
                let p2 = geo_of(&b[1]).ok_or_else(|| EngineError::bad("bad $box"))?.centroid();
                return Ok(Geometry::Polygon(vec![p1, (p2.0, p1.1), p2, (p1.0, p2.1), p1]));
            }
        }
        if let Some(c) = m.get("$centerSphere").or_else(|| m.get("$center")).and_then(|c| c.as_array()) {
            if c.len() == 2 {
                let center = geo_of(&c[0]).ok_or_else(|| EngineError::bad("bad $center"))?.centroid();
                let r_m = c[1].as_f64().unwrap_or(0.0) * if m.contains_key("$centerSphere") { 6_371_008.8 } else { 1.0 };
                // approximate the circle as a 32-gon
                let mut ring = Vec::new();
                for i in 0..=32 {
                    let a = (i as f64) / 32.0 * std::f64::consts::TAU;
                    let dlat = (r_m / 6_371_008.8).to_degrees();
                    let dlon = dlat / center.1.to_radians().cos().max(1e-9);
                    ring.push((center.0 + dlon * a.cos(), center.1 + dlat * a.sin()));
                }
                return Ok(Geometry::Polygon(ring));
            }
        }
    }
    geo_of(arg).ok_or_else(|| EngineError::bad("bad geo shape"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn m(f: &str, d: &str) -> bool {
        let f = json::parse_document(f).unwrap();
        let d = json::parse(d).unwrap();
        matches(&f, &d).unwrap()
    }
    #[test]
    fn filters() {
        let d = r#"{"a": 5, "tags": ["x","y"], "items": [{"p": 1}, {"p": 7}], "name": "Ada", "loc": {"$geo": {"type":"Point","coordinates":[77.59,12.97]}}}"#;
        assert!(m(r#"{"a": 5}"#, d));
        assert!(m(r#"{"a": {"$gt": 4, "$lt": 6}}"#, d));
        assert!(!m(r#"{"a": {"$gt": "4"}}"#, d));
        assert!(m(r#"{"tags": "x"}"#, d));
        assert!(m(r#"{"tags": {"$all": ["x", "y"]}}"#, d));
        assert!(m(r#"{"items.p": 7}"#, d));
        assert!(m(r#"{"items": {"$elemMatch": {"p": {"$gte": 7}}}}"#, d));
        assert!(m(r#"{"name": {"$regex": "^ad", "$options": "i"}}"#, d));
        assert!(m(r#"{"$or": [{"a": 1}, {"name": "Ada"}]}"#, d));
        assert!(m(r#"{"missing": null}"#, d));
        assert!(!m(r#"{"missing": {"$exists": true}}"#, d));
        assert!(m(r#"{"$expr": {"$gt": ["$a", 4]}}"#, d));
        assert!(m(r#"{"loc": {"$near": {"point": [77.6, 12.98], "maxDistance": 5000}}}"#, d));
        assert!(!m(r#"{"loc": {"$near": {"point": [78.6, 12.98], "maxDistance": 5000}}}"#, d));
        assert!(m(r#"{"$text": "ada"}"#, d));
    }
}
