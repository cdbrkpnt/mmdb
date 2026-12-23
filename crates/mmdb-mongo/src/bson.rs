//! A small BSON codec between bytes and mmdb `Value`s.
//!
//! Mapping:
//! | BSON | mmdb |
//! |------|------|
//! | double | `Float` |
//! | string, symbol | `Text` |
//! | document | `Map` (extended-JSON tagged documents such as `{"$ref":..}`, `{"$vector":..}` become their mmdb type) |
//! | array | `Array` |
//! | binary subtype 4 | `Uuid`; other subtypes | `Bytes` |
//! | ObjectId | `Text` of 24 hex characters (a top-level `_id` text of 24 hex characters is encoded back as ObjectId) |
//! | bool | `Bool` |
//! | UTC datetime | `Timestamp` |
//! | null, undefined | `Null` |
//! | regex | `Map {"$regex", "$options"}` |
//! | int32, int64 | `Int` (encoded as int32 when it fits, int64 otherwise) |
//! | timestamp | `Int` |
//! | decimal128 | `Float` (converted through f64: exact up to about 15 significant digits; larger precisions and quantum are lost) |
//! | minKey, maxKey | `Map {"$minKey": 1}` / `Map {"$maxKey": 1}` |
//! | JS code, DBPointer | error |
//!
//! mmdb values with no BSON counterpart (`Ref`, `Vector`, `Geo`, `Blob`,
//! `Duration`) are encoded as their extended JSON tagged documents.

use mmdb_types::{json, Document, Value};

const T_DOUBLE: u8 = 0x01;
const T_STRING: u8 = 0x02;
const T_DOC: u8 = 0x03;
const T_ARRAY: u8 = 0x04;
const T_BINARY: u8 = 0x05;
const T_UNDEFINED: u8 = 0x06;
const T_OBJECTID: u8 = 0x07;
const T_BOOL: u8 = 0x08;
const T_DATETIME: u8 = 0x09;
const T_NULL: u8 = 0x0A;
const T_REGEX: u8 = 0x0B;
const T_DBPOINTER: u8 = 0x0C;
const T_JS: u8 = 0x0D;
const T_SYMBOL: u8 = 0x0E;
const T_JS_SCOPE: u8 = 0x0F;
const T_INT32: u8 = 0x10;
const T_TIMESTAMP: u8 = 0x11;
const T_INT64: u8 = 0x12;
const T_DECIMAL128: u8 = 0x13;
const T_MINKEY: u8 = 0xFF;
const T_MAXKEY: u8 = 0x7F;

fn is_hex24(s: &str) -> bool {
    s.len() == 24 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// ------------------------------------------------------------------ encode

pub fn encode_doc(doc: &Document) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    encode_doc_into(doc, &mut out, true, &[]);
    out
}

/// Encode a document with `first` as its leading element (MongoDB names a
/// command by its first key, which `Document` ordering does not preserve).
pub fn encode_doc_first(doc: &Document, first: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    let start = out.len();
    out.extend_from_slice(&0i32.to_le_bytes());
    if let Some(v) = doc.get(first) {
        encode_element(first, v, &mut out, true, &[], "");
    }
    for (k, v) in doc {
        if k != first {
            encode_element(k, v, &mut out, true, &[], "");
        }
    }
    out.push(0);
    let len = (out.len() - start) as i32;
    out[start..start + 4].copy_from_slice(&len.to_le_bytes());
    out
}

/// Encode a server reply: `cursor.id` is always int64, as drivers expect.
pub fn encode_reply(doc: &Document) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    encode_doc_into(doc, &mut out, true, &["cursor.id"]);
    out
}

fn encode_doc_into(doc: &Document, out: &mut Vec<u8>, top: bool, force_i64: &[&str]) {
    encode_doc_at(doc, out, top, force_i64, "");
}

fn encode_doc_at(doc: &Document, out: &mut Vec<u8>, top: bool, force_i64: &[&str], path: &str) {
    let start = out.len();
    out.extend_from_slice(&0i32.to_le_bytes());
    // `_id` first, as MongoDB does.
    if let Some(id) = doc.get("_id") {
        encode_element("_id", id, out, top, force_i64, path);
    }
    for (k, v) in doc {
        if k == "_id" {
            continue;
        }
        encode_element(k, v, out, top, force_i64, path);
    }
    out.push(0);
    let len = (out.len() - start) as i32;
    out[start..start + 4].copy_from_slice(&len.to_le_bytes());
}

fn elem_header(out: &mut Vec<u8>, t: u8, name: &str) {
    out.push(t);
    out.extend_from_slice(name.as_bytes());
    out.push(0);
}

fn put_string(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&((s.len() + 1) as i32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

fn encode_element(name: &str, v: &Value, out: &mut Vec<u8>, top: bool, force_i64: &[&str], path: &str) {
    let full = if path.is_empty() { name.to_string() } else { format!("{path}.{name}") };
    match v {
        Value::Null => elem_header(out, T_NULL, name),
        Value::Bool(b) => {
            elem_header(out, T_BOOL, name);
            out.push(*b as u8);
        }
        Value::Int(i) => {
            if *i >= i32::MIN as i64 && *i <= i32::MAX as i64 && !force_i64.contains(&full.as_str()) {
                elem_header(out, T_INT32, name);
                out.extend_from_slice(&(*i as i32).to_le_bytes());
            } else {
                elem_header(out, T_INT64, name);
                out.extend_from_slice(&i.to_le_bytes());
            }
        }
        Value::Float(f) => {
            elem_header(out, T_DOUBLE, name);
            out.extend_from_slice(&f.to_le_bytes());
        }
        Value::Text(s) => {
            if top && name == "_id" && is_hex24(s) {
                if let Ok(b) = hex::decode(s) {
                    elem_header(out, T_OBJECTID, name);
                    out.extend_from_slice(&b);
                    return;
                }
            }
            elem_header(out, T_STRING, name);
            put_string(out, s);
        }
        Value::Bytes(b) => {
            elem_header(out, T_BINARY, name);
            out.extend_from_slice(&(b.len() as i32).to_le_bytes());
            out.push(0);
            out.extend_from_slice(b);
        }
        Value::Uuid(u) => {
            elem_header(out, T_BINARY, name);
            out.extend_from_slice(&16i32.to_le_bytes());
            out.push(4);
            out.extend_from_slice(u);
        }
        Value::Timestamp(ns) => {
            elem_header(out, T_DATETIME, name);
            out.extend_from_slice(&ns.div_euclid(1_000_000).to_le_bytes());
        }
        Value::Array(a) => {
            elem_header(out, T_ARRAY, name);
            let start = out.len();
            out.extend_from_slice(&0i32.to_le_bytes());
            for (i, el) in a.iter().enumerate() {
                encode_element(&i.to_string(), el, out, false, force_i64, &full);
            }
            out.push(0);
            let len = (out.len() - start) as i32;
            out[start..start + 4].copy_from_slice(&len.to_le_bytes());
        }
        Value::Map(m) => {
            // {$regex, $options} round-trips as a BSON regex
            if m.len() <= 2 && m.contains_key("$regex") && m.keys().all(|k| k == "$regex" || k == "$options") {
                if let Some(Value::Text(pat)) = m.get("$regex") {
                    elem_header(out, T_REGEX, name);
                    out.extend_from_slice(pat.as_bytes());
                    out.push(0);
                    let opts = m.get("$options").and_then(|o| o.as_str()).unwrap_or("");
                    let mut sorted: Vec<char> = opts.chars().collect();
                    sorted.sort();
                    out.extend(sorted.iter().map(|c| *c as u8));
                    out.push(0);
                    return;
                }
            }
            elem_header(out, T_DOC, name);
            encode_doc_at(m, out, false, force_i64, &full);
        }
        Value::Duration(_) | Value::Ref(_) | Value::Vector(_) | Value::Geo(_) | Value::Blob { .. } => {
            // extended JSON tagged document
            let j = json::to_json(v);
            let tagged = json::from_json(&j).ok().and_then(|_| serde_to_doc(&j)).unwrap_or_default();
            elem_header(out, T_DOC, name);
            encode_doc_at(&tagged, out, false, force_i64, &full);
        }
    }
}

/// Convert a serde_json object into a plain `Document` without applying
/// extended-JSON type tags (so the tag survives as a document).
fn serde_to_doc(j: &serde_json::Value) -> Option<Document> {
    fn conv(j: &serde_json::Value) -> Value {
        match j {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::Number(n) => n.as_i64().map(Value::Int).unwrap_or_else(|| Value::Float(n.as_f64().unwrap_or(0.0))),
            serde_json::Value::String(s) => Value::Text(s.clone()),
            serde_json::Value::Array(a) => Value::Array(a.iter().map(conv).collect()),
            serde_json::Value::Object(o) => Value::Map(o.iter().map(|(k, v)| (k.clone(), conv(v))).collect()),
        }
    }
    match conv(j) {
        Value::Map(m) => Some(m),
        _ => None,
    }
}

// ------------------------------------------------------------------ decode

#[derive(Debug)]
pub struct BsonError(pub String);
impl std::fmt::Display for BsonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bson: {}", self.0)
    }
}
impl std::error::Error for BsonError {}

type R<T> = Result<T, BsonError>;

fn need(b: &[u8], pos: usize, n: usize) -> R<&[u8]> {
    b.get(pos..pos + n).ok_or_else(|| BsonError("truncated".into()))
}

fn cstring(b: &[u8], pos: &mut usize) -> R<String> {
    let end = b[*pos..].iter().position(|x| *x == 0).ok_or_else(|| BsonError("unterminated cstring".into()))?;
    let s = String::from_utf8(b[*pos..*pos + end].to_vec()).map_err(|_| BsonError("utf8".into()))?;
    *pos += end + 1;
    Ok(s)
}

fn string(b: &[u8], pos: &mut usize) -> R<String> {
    let len = i32::from_le_bytes(need(b, *pos, 4)?.try_into().unwrap()) as usize;
    *pos += 4;
    if len == 0 {
        return Err(BsonError("bad string length".into()));
    }
    let raw = need(b, *pos, len)?;
    *pos += len;
    String::from_utf8(raw[..len - 1].to_vec()).map_err(|_| BsonError("utf8".into()))
}

/// Name of the first element of an encoded document (BSON preserves
/// order; `Document` does not, and MongoDB commands are named by their
/// first key).
pub fn first_key(b: &[u8]) -> Option<String> {
    if b.len() < 6 {
        return None;
    }
    let mut pos = 5;
    cstring(b, &mut pos).ok()
}

/// Decode one document from the front of `b`; returns it and the bytes used.
pub fn decode_doc(b: &[u8]) -> anyhow::Result<(Document, usize)> {
    let mut pos = 0;
    let (v, _) = decode_container(b, &mut pos, false).map_err(|e| anyhow::anyhow!("{e}"))?;
    match v {
        Value::Map(m) => Ok((m, pos)),
        _ => Err(anyhow::anyhow!("bson: expected document")),
    }
}

fn decode_container(b: &[u8], pos: &mut usize, is_array: bool) -> R<(Value, usize)> {
    let start = *pos;
    let len = i32::from_le_bytes(need(b, *pos, 4)?.try_into().unwrap()) as usize;
    if len < 5 || start + len > b.len() {
        return Err(BsonError(format!("bad document length {len}")));
    }
    *pos += 4;
    let end = start + len;
    let mut doc = Document::new();
    let mut arr = Vec::new();
    while *pos < end - 1 {
        let t = b[*pos];
        *pos += 1;
        let name = cstring(b, pos)?;
        let v = decode_value(t, b, pos)?;
        if is_array {
            arr.push(v);
        } else {
            doc.insert(name, v);
        }
    }
    if b.get(end - 1) != Some(&0) {
        return Err(BsonError("missing document terminator".into()));
    }
    *pos = end;
    if is_array {
        Ok((Value::Array(arr), len))
    } else {
        Ok((Value::Map(retag(doc)), len))
    }
}

/// Turn extended-JSON tagged documents (`{"$ref": ..}`, `{"$vector": ..}`,
/// `{"$geo": ..}`, `{"$blob": ..}`, `{"$duration": ..}`, `{"$date": ..}`)
/// into their mmdb types. Query operators are left alone.
fn retag(doc: Document) -> Document {
    if doc.len() == 1 {
        let k = doc.keys().next().unwrap();
        if matches!(k.as_str(), "$ref" | "$vector" | "$geo" | "$blob" | "$duration" | "$date" | "$uuid" | "$bytes") {
            if let Ok(v) = json::from_json(&json::to_json(&Value::Map(doc.clone()))) {
                if !matches!(v, Value::Map(_)) {
                    let mut m = Document::new();
                    m.insert("__retag".into(), v);
                    return m;
                }
            }
        }
    }
    doc
}

fn unwrap_retag(v: Value) -> Value {
    match v {
        Value::Map(mut m) if m.len() == 1 && m.contains_key("__retag") => m.remove("__retag").unwrap(),
        other => other,
    }
}

fn decode_value(t: u8, b: &[u8], pos: &mut usize) -> R<Value> {
    Ok(match t {
        T_DOUBLE => {
            let f = f64::from_le_bytes(need(b, *pos, 8)?.try_into().unwrap());
            *pos += 8;
            Value::Float(f)
        }
        T_STRING | T_SYMBOL => Value::Text(string(b, pos)?),
        T_DOC => unwrap_retag(decode_container(b, pos, false)?.0),
        T_ARRAY => decode_container(b, pos, true)?.0,
        T_BINARY => {
            let len = i32::from_le_bytes(need(b, *pos, 4)?.try_into().unwrap()) as usize;
            *pos += 4;
            let subtype = *need(b, *pos, 1)?.first().unwrap();
            *pos += 1;
            let raw = need(b, *pos, len)?.to_vec();
            *pos += len;
            if subtype == 4 && raw.len() == 16 {
                Value::Uuid(raw.try_into().unwrap())
            } else if subtype == 2 && raw.len() >= 4 {
                Value::Bytes(raw[4..].to_vec()) // old binary: inner length prefix
            } else {
                Value::Bytes(raw)
            }
        }
        T_UNDEFINED | T_NULL => Value::Null,
        T_OBJECTID => {
            let raw = need(b, *pos, 12)?;
            *pos += 12;
            Value::Text(hex::encode(raw))
        }
        T_BOOL => {
            let v = *need(b, *pos, 1)?.first().unwrap();
            *pos += 1;
            Value::Bool(v != 0)
        }
        T_DATETIME => {
            let ms = i64::from_le_bytes(need(b, *pos, 8)?.try_into().unwrap());
            *pos += 8;
            Value::Timestamp(ms.saturating_mul(1_000_000))
        }
        T_REGEX => {
            let pat = cstring(b, pos)?;
            let opts = cstring(b, pos)?;
            let mut m = Document::new();
            m.insert("$regex".into(), Value::Text(pat));
            if !opts.is_empty() {
                m.insert("$options".into(), Value::Text(opts));
            }
            Value::Map(m)
        }
        T_INT32 => {
            let i = i32::from_le_bytes(need(b, *pos, 4)?.try_into().unwrap());
            *pos += 4;
            Value::Int(i as i64)
        }
        T_TIMESTAMP | T_INT64 => {
            let i = i64::from_le_bytes(need(b, *pos, 8)?.try_into().unwrap());
            *pos += 8;
            Value::Int(i)
        }
        T_DECIMAL128 => {
            let raw: [u8; 16] = need(b, *pos, 16)?.try_into().unwrap();
            *pos += 16;
            Value::Float(decimal128_to_f64(&raw))
        }
        T_MINKEY => Value::Map(Document::from([("$minKey".to_string(), Value::Int(1))])),
        T_MAXKEY => Value::Map(Document::from([("$maxKey".to_string(), Value::Int(1))])),
        T_JS | T_JS_SCOPE | T_DBPOINTER => return Err(BsonError("JavaScript code and DBPointer are not supported".into())),
        other => return Err(BsonError(format!("unknown element type {other:#x}"))),
    })
}

/// Decode an IEEE 754-2008 decimal128 (BID encoding, little-endian) to f64.
/// Precision note: decimal128 carries 34 significant digits; f64 keeps about
/// 15 to 17, so values are rounded and the quantum (trailing zeros) is lost.
pub fn decimal128_to_f64(raw: &[u8; 16]) -> f64 {
    let bits = u128::from_le_bytes(*raw);
    let sign = if bits >> 127 == 1 { -1.0 } else { 1.0 };
    let (exp_biased, significand): (i32, u128) = if (bits >> 125) & 0b11 == 0b11 {
        if (bits >> 123) & 0b11 == 0b11 {
            return if (bits >> 122) & 1 == 1 { f64::NAN } else { sign * f64::INFINITY };
        }
        let e = ((bits >> 111) & 0x3FFF) as i32;
        let m = (1u128 << 113) | (bits & ((1u128 << 111) - 1));
        (e, m)
    } else {
        let e = ((bits >> 113) & 0x3FFF) as i32;
        let m = bits & ((1u128 << 113) - 1);
        (e, m)
    };
    // non-canonical significands (>= 10^34) are treated as zero, as the spec allows
    if significand >= 10u128.pow(34) {
        return sign * 0.0;
    }
    let exp = exp_biased - 6176;
    sign * (significand as f64) * 10f64.powi(exp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmdb_types::doc;

    #[test]
    fn roundtrip() {
        let d = doc! {
            "_id" => "507f1f77bcf86cd799439011",
            "name" => "Ada",
            "n" => 42i64,
            "big" => 1i64 << 40,
            "f" => 2.5f64,
            "ok" => true,
            "nil" => Value::Null,
            "when" => Value::Timestamp(1_700_000_000_000_000_000),
            "bytes" => Value::Bytes(vec![1, 2, 3]),
            "uuid" => Value::Uuid([7u8; 16]),
            "tags" => Value::Array(vec!["a".into(), 1i64.into()]),
            "nested" => Value::Map(doc! {"x" => Value::Map(doc! {"y" => 1i64})}),
            "re" => Value::Map(doc! {"$regex" => "^a", "$options" => "i"}),
            "ref" => Value::Ref(mmdb_types::Ref { collection: "users".into(), id: Box::new("u1".into()) }),
            "vec" => Value::Vector(vec![1.0, 2.0])
        };
        let bytes = encode_doc(&d);
        // _id must have been written as an ObjectId
        assert_eq!(bytes[4], T_OBJECTID);
        let (back, used) = decode_doc(&bytes).unwrap();
        assert_eq!(used, bytes.len());
        assert_eq!(back, d);
    }

    #[test]
    fn cursor_id_is_int64() {
        let d = doc! {"cursor" => Value::Map(doc! {"id" => 0i64}), "ok" => 1.0f64};
        let bytes = encode_reply(&d);
        // find the "id" element type: after outer len(4) + type(1) + "cursor\0"(7) + inner len(4)
        assert_eq!(bytes[4 + 1 + 7 + 4], T_INT64);
        let (back, _) = decode_doc(&bytes).unwrap();
        assert_eq!(back, d);
    }

    fn dec_doc(raw: [u8; 16]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0i32.to_le_bytes());
        b.push(T_DECIMAL128);
        b.extend_from_slice(b"d\0");
        b.extend_from_slice(&raw);
        b.push(T_MINKEY);
        b.extend_from_slice(b"lo\0");
        b.push(T_MAXKEY);
        b.extend_from_slice(b"hi\0");
        b.push(0);
        let len = b.len() as i32;
        b[0..4].copy_from_slice(&len.to_le_bytes());
        b
    }

    #[test]
    fn decodes_decimal128_and_min_max_key() {
        // 0E-6176 canonical zero: exponent field 0 -> value 0
        let (d, _) = decode_doc(&dec_doc([0u8; 16])).unwrap();
        assert_eq!(d.get("d"), Some(&Value::Float(0.0)));
        assert_eq!(d.get("lo"), Some(&Value::Map(Document::from([("$minKey".to_string(), Value::Int(1))]))));
        assert_eq!(d.get("hi"), Some(&Value::Map(Document::from([("$maxKey".to_string(), Value::Int(1))]))));
        // 123.45 = 12345 x 10^-2: exponent biased 6174, significand 12345
        let bits: u128 = ((6174u128) << 113) | 12345u128;
        let (d, _) = decode_doc(&dec_doc(bits.to_le_bytes())).unwrap();
        assert!((d.get("d").unwrap().as_f64().unwrap() - 123.45).abs() < 1e-9);
        // negative with positive exponent: -7 x 10^3
        let bits: u128 = (1u128 << 127) | ((6179u128) << 113) | 7u128;
        let (d, _) = decode_doc(&dec_doc(bits.to_le_bytes())).unwrap();
        assert_eq!(d.get("d").unwrap().as_f64().unwrap(), -7000.0);
        // infinity and NaN
        let inf: u128 = 0b11110u128 << 122;
        assert!(decimal128_to_f64(&inf.to_le_bytes()).is_infinite());
        let nan: u128 = 0b11111u128 << 122;
        assert!(decimal128_to_f64(&nan.to_le_bytes()).is_nan());
    }
}
