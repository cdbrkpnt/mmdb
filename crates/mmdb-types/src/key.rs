//! Memcomparable encoding: `encode(a) < encode(b)` as bytes exactly when
//! `compare(a, b) == Less`. Used for document keys, index entries and
//! range scans in the kernel.

use crate::geo::Geometry;
use crate::value::compare;
use crate::{Document, Ref, Result, TypeError, Value};

const K_NULL: u8 = 0x05;
const K_FALSE: u8 = 0x10;
const K_TRUE: u8 = 0x11;
const K_NUM: u8 = 0x20;
const K_TEXT: u8 = 0x30;
const K_BYTES: u8 = 0x38;
const K_TS: u8 = 0x40;
const K_DUR: u8 = 0x48;
const K_UUID: u8 = 0x50;
const K_REF: u8 = 0x58;
const K_ARRAY: u8 = 0x60;
const K_MAP: u8 = 0x68;
const K_VECTOR: u8 = 0x70;
const K_GEO: u8 = 0x78;
const K_BLOB: u8 = 0x80;
const K_END: u8 = 0x00; // terminator for variable-length containers

pub fn encode(v: &Value) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    encode_into(v, &mut out);
    out
}

/// Encode so that the result sorts in descending order.
pub fn encode_desc(v: &Value) -> Vec<u8> {
    encode(v).into_iter().map(|b| !b).collect()
}

fn put_bytes_escaped(out: &mut Vec<u8>, b: &[u8]) {
    for &x in b {
        if x == 0x00 {
            out.push(0x00);
            out.push(0xFF);
        } else {
            out.push(x);
        }
    }
    out.push(0x00);
    out.push(0x00);
}

fn put_i64(out: &mut Vec<u8>, v: i64) {
    out.extend_from_slice(&((v as u64) ^ (1u64 << 63)).to_be_bytes());
}

fn put_f64(out: &mut Vec<u8>, f: f64) {
    let bits = f.to_bits();
    let enc = if (bits >> 63) == 0 { bits | (1u64 << 63) } else { !bits };
    out.extend_from_slice(&enc.to_be_bytes());
}

pub fn encode_into(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.push(K_NULL),
        Value::Bool(false) => out.push(K_FALSE),
        Value::Bool(true) => out.push(K_TRUE),
        // All numbers are encoded as f64 for cross-type ordering; the exact
        // i64 follows for integers that do not round-trip through f64.
        Value::Int(i) => {
            out.push(K_NUM);
            put_f64(out, *i as f64);
            if (*i as f64) as i64 != *i || i.unsigned_abs() > (1u64 << 53) {
                put_i64(out, *i);
            } else {
                put_i64(out, 0);
            }
        }
        Value::Float(f) => {
            out.push(K_NUM);
            put_f64(out, *f);
            put_i64(out, 0);
        }
        Value::Text(s) => {
            out.push(K_TEXT);
            put_bytes_escaped(out, s.as_bytes());
        }
        Value::Bytes(b) => {
            out.push(K_BYTES);
            put_bytes_escaped(out, b);
        }
        Value::Timestamp(t) => {
            out.push(K_TS);
            put_i64(out, *t);
        }
        Value::Duration(t) => {
            out.push(K_DUR);
            put_i64(out, *t);
        }
        Value::Uuid(u) => {
            out.push(K_UUID);
            out.extend_from_slice(u);
        }
        Value::Ref(r) => {
            out.push(K_REF);
            put_bytes_escaped(out, r.collection.as_bytes());
            encode_into(&r.id, out);
        }
        Value::Array(a) => {
            out.push(K_ARRAY);
            for el in a {
                out.push(0x01);
                encode_into(el, out);
            }
            out.push(K_END);
        }
        Value::Map(m) => {
            out.push(K_MAP);
            for (k, el) in m {
                out.push(0x01);
                put_bytes_escaped(out, k.as_bytes());
                encode_into(el, out);
            }
            out.push(K_END);
        }
        Value::Vector(vs) => {
            out.push(K_VECTOR);
            for f in vs {
                out.push(0x01);
                put_f64(out, *f as f64);
            }
            out.push(K_END);
        }
        Value::Geo(g) => {
            out.push(K_GEO);
            put_bytes_escaped(out, &g.canonical_bytes());
        }
        Value::Blob { hash, .. } => {
            out.push(K_BLOB);
            out.extend_from_slice(hash);
        }
    }
}

fn get_i64(b: &[u8], pos: &mut usize) -> Result<i64> {
    let s = b.get(*pos..*pos + 8).ok_or_else(|| TypeError::Encoding("key truncated".into()))?;
    *pos += 8;
    Ok((u64::from_be_bytes(s.try_into().unwrap()) ^ (1u64 << 63)) as i64)
}

fn get_f64(b: &[u8], pos: &mut usize) -> Result<f64> {
    let s = b.get(*pos..*pos + 8).ok_or_else(|| TypeError::Encoding("key truncated".into()))?;
    *pos += 8;
    let enc = u64::from_be_bytes(s.try_into().unwrap());
    let bits = if (enc >> 63) == 1 { enc & !(1u64 << 63) } else { !enc };
    Ok(f64::from_bits(bits))
}

fn get_bytes_escaped(b: &[u8], pos: &mut usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let x = *b.get(*pos).ok_or_else(|| TypeError::Encoding("key truncated".into()))?;
        *pos += 1;
        if x == 0x00 {
            let y = *b.get(*pos).ok_or_else(|| TypeError::Encoding("key truncated".into()))?;
            *pos += 1;
            match y {
                0x00 => return Ok(out),
                0xFF => out.push(0x00),
                _ => return Err(TypeError::Encoding("bad escape".into())),
            }
        } else {
            out.push(x);
        }
    }
}

/// Decode one value from a key at `pos`, advancing it. Used to recover
/// `_id`s from index entries.
pub fn decode_at(b: &[u8], pos: &mut usize) -> Result<Value> {
    let tag = *b.get(*pos).ok_or_else(|| TypeError::Encoding("key empty".into()))?;
    *pos += 1;
    Ok(match tag {
        K_NULL => Value::Null,
        K_FALSE => Value::Bool(false),
        K_TRUE => Value::Bool(true),
        K_NUM => {
            let f = get_f64(b, pos)?;
            let exact = get_i64(b, pos)?;
            if exact != 0 {
                Value::Int(exact)
            } else if f.fract() == 0.0 && f.abs() <= (1u64 << 53) as f64 {
                Value::Int(f as i64)
            } else {
                Value::Float(f)
            }
        }
        K_TEXT => Value::Text(String::from_utf8(get_bytes_escaped(b, pos)?).map_err(|_| TypeError::Encoding("utf8".into()))?),
        K_BYTES => Value::Bytes(get_bytes_escaped(b, pos)?),
        K_TS => Value::Timestamp(get_i64(b, pos)?),
        K_DUR => Value::Duration(get_i64(b, pos)?),
        K_UUID => {
            let s = b.get(*pos..*pos + 16).ok_or_else(|| TypeError::Encoding("key truncated".into()))?;
            *pos += 16;
            Value::Uuid(s.try_into().unwrap())
        }
        K_REF => {
            let c = String::from_utf8(get_bytes_escaped(b, pos)?).map_err(|_| TypeError::Encoding("utf8".into()))?;
            let id = decode_at(b, pos)?;
            Value::Ref(Ref { collection: c, id: Box::new(id) })
        }
        K_ARRAY => {
            let mut a = Vec::new();
            loop {
                let m = *b.get(*pos).ok_or_else(|| TypeError::Encoding("key truncated".into()))?;
                *pos += 1;
                if m == K_END {
                    break;
                }
                a.push(decode_at(b, pos)?);
            }
            Value::Array(a)
        }
        K_MAP => {
            let mut d = Document::new();
            loop {
                let m = *b.get(*pos).ok_or_else(|| TypeError::Encoding("key truncated".into()))?;
                *pos += 1;
                if m == K_END {
                    break;
                }
                let k = String::from_utf8(get_bytes_escaped(b, pos)?).map_err(|_| TypeError::Encoding("utf8".into()))?;
                let v = decode_at(b, pos)?;
                d.insert(k, v);
            }
            Value::Map(d)
        }
        K_VECTOR => {
            let mut vs = Vec::new();
            loop {
                let m = *b.get(*pos).ok_or_else(|| TypeError::Encoding("key truncated".into()))?;
                *pos += 1;
                if m == K_END {
                    break;
                }
                vs.push(get_f64(b, pos)? as f32);
            }
            Value::Vector(vs)
        }
        K_GEO => {
            let raw = get_bytes_escaped(b, pos)?;
            Value::Geo(geo_from_canonical(&raw)?)
        }
        K_BLOB => {
            let s = b.get(*pos..*pos + 32).ok_or_else(|| TypeError::Encoding("key truncated".into()))?;
            *pos += 32;
            Value::Blob { hash: s.try_into().unwrap(), len: 0 }
        }
        other => return Err(TypeError::Encoding(format!("bad key tag {other:#x}"))),
    })
}

fn geo_from_canonical(raw: &[u8]) -> Result<Geometry> {
    let kind = *raw.first().ok_or_else(|| TypeError::Encoding("geo".into()))?;
    let body = &raw[1..];
    let pts: Vec<(f64, f64)> =
        body.as_chunks::<16>().0.iter().map(|c| (f64::from_be_bytes(c[..8].try_into().unwrap()), f64::from_be_bytes(c[8..].try_into().unwrap()))).collect();
    Ok(match kind {
        0 => Geometry::Point(pts[0].0, pts[0].1),
        1 => Geometry::Polygon(pts),
        _ => Geometry::LineString(pts),
    })
}

pub fn decode(b: &[u8]) -> Result<Value> {
    let mut pos = 0;
    decode_at(b, &mut pos)
}

/// The smallest byte string greater than every string with this prefix.
pub fn prefix_end(prefix: &[u8]) -> Vec<u8> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.pop() {
        if last < 0xFF {
            end.push(last + 1);
            return end;
        }
    }
    vec![0xFF; prefix.len() + 1]
}

#[allow(dead_code)]
fn _assert_order(a: &Value, b: &Value) -> bool {
    encode(a).cmp(&encode(b)) == compare(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc;
    #[test]
    fn order_preserving() {
        let vals = vec![
            Value::Null,
            Value::Bool(false),
            Value::Bool(true),
            Value::Float(-1e300),
            Value::Int(-5),
            Value::Float(-0.5),
            Value::Int(0),
            Value::Float(0.5),
            Value::Int(1),
            Value::Float(1.5),
            Value::Int(2),
            Value::Int(1 << 60),
            Value::Int((1 << 60) + 1),
            Value::Text("".into()),
            Value::Text("a".into()),
            Value::Text("a\0b".into()),
            Value::Text("ab".into()),
            Value::Text("b".into()),
            Value::Bytes(vec![0]),
            Value::Bytes(vec![0, 0]),
            Value::Bytes(vec![1]),
            Value::Timestamp(-1),
            Value::Timestamp(5),
            Value::Uuid([0; 16]),
            Value::Uuid([1; 16]),
            Value::Array(vec![]),
            Value::Array(vec![Value::Int(1)]),
            Value::Array(vec![Value::Int(1), Value::Int(0)]),
            Value::Array(vec![Value::Int(2)]),
            Value::Map(doc! {"a" => 1i64}),
            Value::Map(doc! {"a" => 1i64, "b" => 1i64}),
            Value::Map(doc! {"b" => 0i64}),
        ];
        for i in 0..vals.len() {
            for j in 0..vals.len() {
                let (a, b) = (&vals[i], &vals[j]);
                assert_eq!(encode(a).cmp(&encode(b)), compare(a, b), "{a:?} vs {b:?}");
            }
            let back = decode(&encode(&vals[i])).unwrap();
            assert_eq!(compare(&back, &vals[i]), std::cmp::Ordering::Equal, "{:?} -> {:?}", vals[i], back);
        }
        assert_eq!(prefix_end(&[1, 2, 0xFF]), vec![1, 3]);
    }
}
