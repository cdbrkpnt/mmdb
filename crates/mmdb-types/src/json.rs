//! Extended JSON: a lossless JSON representation of every value type.
//!
//! Types JSON lacks are wrapped in a single-key object:
//! `{"$date": "2026-12-22T10:00:00Z"}`, `{"$uuid": "..."}`,
//! `{"$bytes": "<base64>"}`, `{"$ref": {"coll": "users", "id": "u1"}}`,
//! `{"$vector": [0.1, 0.2]}`, `{"$geo": <GeoJSON>}`,
//! `{"$blob": {"hash": "<hex>", "len": 123}}`, `{"$duration": "30m"}`.
//! Plain JSON numbers become `Int` when integral, otherwise `Float`.

use base64::Engine as _;
use serde_json::{Map, Number, Value as J};

use crate::geo::Geometry;
use crate::time::{format_duration, format_rfc3339, parse_duration, parse_rfc3339};
use crate::{Document, Ref, Result, TypeError, Value};

pub fn from_json(j: &J) -> Result<Value> {
    Ok(match j {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Int(i)
            } else if let Some(u) = n.as_u64() {
                if u <= i64::MAX as u64 {
                    Value::Int(u as i64)
                } else {
                    Value::Float(u as f64)
                }
            } else {
                Value::Float(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        J::String(s) => Value::Text(s.clone()),
        J::Array(a) => Value::Array(a.iter().map(from_json).collect::<Result<_>>()?),
        J::Object(o) => {
            if o.len() == 1 {
                let (k, v) = o.iter().next().unwrap();
                if let Some(tagged) = from_tagged(k, v)? {
                    return Ok(tagged);
                }
            }
            let mut d = Document::new();
            for (k, v) in o {
                d.insert(k.clone(), from_json(v)?);
            }
            Value::Map(d)
        }
    })
}

fn from_tagged(k: &str, v: &J) -> Result<Option<Value>> {
    let bad = |what: &str| TypeError::Encoding(format!("bad {what}: {v}"));
    Ok(Some(match k {
        "$date" | "$ts" | "$timestamp" => match v {
            J::String(s) => Value::Timestamp(parse_rfc3339(s)?),
            J::Number(n) => Value::Timestamp(n.as_i64().ok_or_else(|| bad("$date"))? * 1_000_000),
            _ => return Err(bad("$date")),
        },
        "$duration" => match v {
            J::String(s) => Value::Duration(parse_duration(s)?),
            J::Number(n) => Value::Duration(n.as_i64().ok_or_else(|| bad("$duration"))?),
            _ => return Err(bad("$duration")),
        },
        "$uuid" => {
            let s = v.as_str().ok_or_else(|| bad("$uuid"))?;
            let u = uuid::Uuid::parse_str(s).map_err(|_| bad("$uuid"))?;
            Value::Uuid(*u.as_bytes())
        }
        "$bytes" | "$binary" => {
            let s = v.as_str().ok_or_else(|| bad("$bytes"))?;
            Value::Bytes(base64::engine::general_purpose::STANDARD.decode(s).map_err(|_| bad("$bytes"))?)
        }
        "$ref" => {
            let o = v.as_object().ok_or_else(|| bad("$ref"))?;
            let coll = o.get("coll").or_else(|| o.get("collection")).and_then(|c| c.as_str()).ok_or_else(|| bad("$ref"))?;
            let id = o.get("id").ok_or_else(|| bad("$ref"))?;
            Value::Ref(Ref { collection: coll.to_string(), id: Box::new(from_json(id)?) })
        }
        "$vector" => {
            let a = v.as_array().ok_or_else(|| bad("$vector"))?;
            Value::Vector(a.iter().map(|x| x.as_f64().map(|f| f as f32).ok_or_else(|| bad("$vector"))).collect::<Result<_>>()?)
        }
        "$geo" => Value::Geo(geo_from_json(v)?),
        "$blob" => {
            let o = v.as_object().ok_or_else(|| bad("$blob"))?;
            let h = o.get("hash").and_then(|h| h.as_str()).ok_or_else(|| bad("$blob"))?;
            let hb = hex::decode(h).map_err(|_| bad("$blob"))?;
            let hash: [u8; 32] = hb.try_into().map_err(|_| bad("$blob"))?;
            let len = o.get("len").and_then(|l| l.as_u64()).unwrap_or(0);
            Value::Blob { hash, len }
        }
        "$float" => Value::Float(v.as_f64().ok_or_else(|| bad("$float"))?),
        _ => return Ok(None),
    }))
}

pub fn geo_from_json(v: &J) -> Result<Geometry> {
    let bad = || TypeError::Encoding(format!("bad GeoJSON: {v}"));
    let o = v.as_object().ok_or_else(bad)?;
    let t = o.get("type").and_then(|t| t.as_str()).ok_or_else(bad)?;
    let coords = o.get("coordinates").ok_or_else(bad)?;
    let pt = |c: &J| -> Result<(f64, f64)> {
        let a = c.as_array().ok_or_else(bad)?;
        if a.len() < 2 {
            return Err(bad());
        }
        Ok((a[0].as_f64().ok_or_else(bad)?, a[1].as_f64().ok_or_else(bad)?))
    };
    Ok(match t {
        "Point" => {
            let (x, y) = pt(coords)?;
            Geometry::Point(x, y)
        }
        "LineString" => Geometry::LineString(coords.as_array().ok_or_else(bad)?.iter().map(pt).collect::<Result<_>>()?),
        "Polygon" => {
            let rings = coords.as_array().ok_or_else(bad)?;
            let outer = rings.first().ok_or_else(bad)?.as_array().ok_or_else(bad)?;
            Geometry::Polygon(outer.iter().map(pt).collect::<Result<_>>()?)
        }
        _ => return Err(bad()),
    })
}

pub fn geo_to_json(g: &Geometry) -> J {
    let p = |(x, y): &(f64, f64)| J::Array(vec![J::from(*x), J::from(*y)]);
    match g {
        Geometry::Point(x, y) => serde_json::json!({"type": "Point", "coordinates": [x, y]}),
        Geometry::LineString(v) => serde_json::json!({"type": "LineString", "coordinates": v.iter().map(p).collect::<Vec<_>>()}),
        Geometry::Polygon(v) => serde_json::json!({"type": "Polygon", "coordinates": [v.iter().map(p).collect::<Vec<_>>()]}),
    }
}

fn tagged(k: &str, v: J) -> J {
    let mut m = Map::new();
    m.insert(k.to_string(), v);
    J::Object(m)
}

pub fn to_json(v: &Value) -> J {
    match v {
        Value::Null => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(i) => J::Number((*i).into()),
        Value::Float(f) => match Number::from_f64(*f) {
            Some(n) => J::Number(n),
            None => tagged("$float", J::String(f.to_string())),
        },
        Value::Text(s) => J::String(s.clone()),
        Value::Bytes(b) => tagged("$bytes", J::String(base64::engine::general_purpose::STANDARD.encode(b))),
        Value::Timestamp(ns) => tagged("$date", J::String(format_rfc3339(*ns))),
        Value::Duration(ns) => tagged("$duration", J::String(format_duration(*ns))),
        Value::Uuid(u) => tagged("$uuid", J::String(uuid::Uuid::from_bytes(*u).to_string())),
        Value::Ref(r) => tagged("$ref", serde_json::json!({"coll": r.collection, "id": to_json(&r.id)})),
        Value::Array(a) => J::Array(a.iter().map(to_json).collect()),
        Value::Map(m) => {
            let mut o = Map::new();
            for (k, v) in m {
                o.insert(k.clone(), to_json(v));
            }
            J::Object(o)
        }
        Value::Vector(vs) => tagged("$vector", J::Array(vs.iter().map(|f| J::from(*f as f64)).collect())),
        Value::Geo(g) => tagged("$geo", geo_to_json(g)),
        Value::Blob { hash, len } => tagged("$blob", serde_json::json!({"hash": hex::encode(hash), "len": len})),
    }
}

pub fn parse(s: &str) -> Result<Value> {
    from_json(&serde_json::from_str(s)?)
}

pub fn parse_document(s: &str) -> Result<Document> {
    match parse(s)? {
        Value::Map(d) => Ok(d),
        _ => Err(TypeError::Encoding("expected a JSON object".into())),
    }
}

pub fn to_string(v: &Value) -> String {
    to_json(v).to_string()
}

pub fn doc_to_json(d: &Document) -> J {
    to_json(&Value::Map(d.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let s = r#"{"a":1,"b":2.5,"c":"x","d":{"$date":"2026-12-22T10:00:00Z"},"e":{"$uuid":"6ba7b810-9dad-11d1-80b4-00c04fd430c8"},"f":{"$bytes":"AQID"},"g":{"$ref":{"coll":"users","id":"u1"}},"h":{"$vector":[1.0,2.0]},"i":{"$geo":{"type":"Point","coordinates":[77.59,12.97]}},"j":[1,{"k":null}],"l":{"$duration":"30m"}}"#;
        let v = parse(s).unwrap();
        let back = to_string(&v);
        let v2 = parse(&back).unwrap();
        assert_eq!(v, v2);
        assert!(matches!(v.as_map().unwrap().get("d"), Some(Value::Timestamp(_))));
    }
}
