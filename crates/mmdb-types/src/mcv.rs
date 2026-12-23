//! MCV: mmdb Compact Value, the binary encoding for stored values.
//!
//! Layout: one tag byte, then a type-specific body. Maps and arrays carry a
//! count and an offset table so a reader can jump to the n-th child without
//! decoding its siblings. All integers in the structure are little-endian or
//! LEB128 varints. Version is implied by the tag space; new tags can be
//! added without breaking old readers of old data.

use crate::geo::Geometry;
use crate::{Document, Ref, Result, TypeError, Value};

const T_NULL: u8 = 0x00;
const T_FALSE: u8 = 0x01;
const T_TRUE: u8 = 0x02;
const T_INT: u8 = 0x03;
const T_FLOAT: u8 = 0x04;
const T_TEXT: u8 = 0x05;
const T_BYTES: u8 = 0x06;
const T_TS: u8 = 0x07;
const T_DUR: u8 = 0x08;
const T_UUID: u8 = 0x09;
const T_REF: u8 = 0x0A;
const T_ARRAY: u8 = 0x0B;
const T_MAP: u8 = 0x0C;
const T_VECTOR: u8 = 0x0D;
const T_GEO_POINT: u8 = 0x0E;
const T_GEO_POLY: u8 = 0x0F;
const T_GEO_LINE: u8 = 0x10;
const T_BLOB: u8 = 0x11;

pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub fn get_varint(b: &[u8], pos: &mut usize) -> Result<u64> {
    let mut v: u64 = 0;
    let mut shift = 0;
    loop {
        let byte = *b.get(*pos).ok_or_else(|| TypeError::Encoding("truncated varint".into()))?;
        *pos += 1;
        v |= ((byte & 0x7F) as u64) << shift;
        if byte & 0x80 == 0 {
            return Ok(v);
        }
        shift += 7;
        if shift > 63 {
            return Err(TypeError::Encoding("varint overflow".into()));
        }
    }
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}
fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

pub fn encode(v: &Value) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    encode_into(v, &mut out);
    out
}

pub fn encode_doc(d: &Document) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    encode_map(d, &mut out);
    out
}

fn encode_map(d: &Document, out: &mut Vec<u8>) {
    out.push(T_MAP);
    put_varint(out, d.len() as u64);
    // offset table: u32 per child, relative to the start of the children area
    let table_pos = out.len();
    out.resize(table_pos + 4 * d.len(), 0);
    let base = out.len();
    for (i, (k, v)) in d.iter().enumerate() {
        let off = (out.len() - base) as u32;
        out[table_pos + 4 * i..table_pos + 4 * i + 4].copy_from_slice(&off.to_le_bytes());
        put_varint(out, k.len() as u64);
        out.extend_from_slice(k.as_bytes());
        encode_into(v, out);
    }
}

pub fn encode_into(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.push(T_NULL),
        Value::Bool(false) => out.push(T_FALSE),
        Value::Bool(true) => out.push(T_TRUE),
        Value::Int(i) => {
            out.push(T_INT);
            put_varint(out, zigzag(*i));
        }
        Value::Float(f) => {
            out.push(T_FLOAT);
            out.extend_from_slice(&f.to_le_bytes());
        }
        Value::Text(s) => {
            out.push(T_TEXT);
            put_varint(out, s.len() as u64);
            out.extend_from_slice(s.as_bytes());
        }
        Value::Bytes(b) => {
            out.push(T_BYTES);
            put_varint(out, b.len() as u64);
            out.extend_from_slice(b);
        }
        Value::Timestamp(t) => {
            out.push(T_TS);
            out.extend_from_slice(&t.to_le_bytes());
        }
        Value::Duration(t) => {
            out.push(T_DUR);
            put_varint(out, zigzag(*t));
        }
        Value::Uuid(u) => {
            out.push(T_UUID);
            out.extend_from_slice(u);
        }
        Value::Ref(r) => {
            out.push(T_REF);
            put_varint(out, r.collection.len() as u64);
            out.extend_from_slice(r.collection.as_bytes());
            encode_into(&r.id, out);
        }
        Value::Array(a) => {
            out.push(T_ARRAY);
            put_varint(out, a.len() as u64);
            let table_pos = out.len();
            out.resize(table_pos + 4 * a.len(), 0);
            let base = out.len();
            for (i, el) in a.iter().enumerate() {
                let off = (out.len() - base) as u32;
                out[table_pos + 4 * i..table_pos + 4 * i + 4].copy_from_slice(&off.to_le_bytes());
                encode_into(el, out);
            }
        }
        Value::Map(m) => encode_map(m, out),
        Value::Vector(vs) => {
            out.push(T_VECTOR);
            put_varint(out, vs.len() as u64);
            for f in vs {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        Value::Geo(g) => match g {
            Geometry::Point(x, y) => {
                out.push(T_GEO_POINT);
                out.extend_from_slice(&x.to_le_bytes());
                out.extend_from_slice(&y.to_le_bytes());
            }
            Geometry::Polygon(pts) | Geometry::LineString(pts) => {
                out.push(if matches!(g, Geometry::Polygon(_)) { T_GEO_POLY } else { T_GEO_LINE });
                put_varint(out, pts.len() as u64);
                for (x, y) in pts {
                    out.extend_from_slice(&x.to_le_bytes());
                    out.extend_from_slice(&y.to_le_bytes());
                }
            }
        },
        Value::Blob { hash, len } => {
            out.push(T_BLOB);
            out.extend_from_slice(hash);
            put_varint(out, *len);
        }
    }
}

pub fn decode(b: &[u8]) -> Result<Value> {
    let mut pos = 0;
    let v = decode_at(b, &mut pos)?;
    if pos != b.len() {
        return Err(TypeError::Encoding(format!("trailing bytes: {} of {}", pos, b.len())));
    }
    Ok(v)
}

pub fn decode_doc(b: &[u8]) -> Result<Document> {
    match decode(b)? {
        Value::Map(d) => Ok(d),
        other => Err(TypeError::Encoding(format!("expected map, found {:?}", other.type_tag()))),
    }
}

fn take<'a>(b: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8]> {
    let end = pos.checked_add(n).ok_or_else(|| TypeError::Encoding("overflow".into()))?;
    let s = b.get(*pos..end).ok_or_else(|| TypeError::Encoding("truncated".into()))?;
    *pos = end;
    Ok(s)
}

fn f64_at(b: &[u8], pos: &mut usize) -> Result<f64> {
    Ok(f64::from_le_bytes(take(b, pos, 8)?.try_into().unwrap()))
}

pub fn decode_at(b: &[u8], pos: &mut usize) -> Result<Value> {
    let tag = *b.get(*pos).ok_or_else(|| TypeError::Encoding("empty".into()))?;
    *pos += 1;
    Ok(match tag {
        T_NULL => Value::Null,
        T_FALSE => Value::Bool(false),
        T_TRUE => Value::Bool(true),
        T_INT => Value::Int(unzigzag(get_varint(b, pos)?)),
        T_FLOAT => Value::Float(f64_at(b, pos)?),
        T_TEXT => {
            let n = get_varint(b, pos)? as usize;
            let s = take(b, pos, n)?;
            Value::Text(std::str::from_utf8(s).map_err(|_| TypeError::Encoding("utf8".into()))?.to_string())
        }
        T_BYTES => {
            let n = get_varint(b, pos)? as usize;
            Value::Bytes(take(b, pos, n)?.to_vec())
        }
        T_TS => Value::Timestamp(i64::from_le_bytes(take(b, pos, 8)?.try_into().unwrap())),
        T_DUR => Value::Duration(unzigzag(get_varint(b, pos)?)),
        T_UUID => Value::Uuid(take(b, pos, 16)?.try_into().unwrap()),
        T_REF => {
            let n = get_varint(b, pos)? as usize;
            let c = std::str::from_utf8(take(b, pos, n)?).map_err(|_| TypeError::Encoding("utf8".into()))?.to_string();
            let id = decode_at(b, pos)?;
            Value::Ref(Ref { collection: c, id: Box::new(id) })
        }
        T_ARRAY => {
            let n = get_varint(b, pos)? as usize;
            take(b, pos, 4 * n)?; // skip offset table
            let mut a = Vec::with_capacity(n.min(1 << 16));
            for _ in 0..n {
                a.push(decode_at(b, pos)?);
            }
            Value::Array(a)
        }
        T_MAP => {
            let n = get_varint(b, pos)? as usize;
            take(b, pos, 4 * n)?;
            let mut d = Document::new();
            for _ in 0..n {
                let kl = get_varint(b, pos)? as usize;
                let k = std::str::from_utf8(take(b, pos, kl)?).map_err(|_| TypeError::Encoding("utf8".into()))?.to_string();
                let v = decode_at(b, pos)?;
                d.insert(k, v);
            }
            Value::Map(d)
        }
        T_VECTOR => {
            let n = get_varint(b, pos)? as usize;
            let raw = take(b, pos, 4 * n)?;
            Value::Vector(raw.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
        }
        T_GEO_POINT => Value::Geo(Geometry::Point(f64_at(b, pos)?, f64_at(b, pos)?)),
        T_GEO_POLY | T_GEO_LINE => {
            let n = get_varint(b, pos)? as usize;
            let mut pts = Vec::with_capacity(n.min(1 << 16));
            for _ in 0..n {
                pts.push((f64_at(b, pos)?, f64_at(b, pos)?));
            }
            Value::Geo(if tag == T_GEO_POLY { Geometry::Polygon(pts) } else { Geometry::LineString(pts) })
        }
        T_BLOB => {
            let hash: [u8; 32] = take(b, pos, 32)?.try_into().unwrap();
            let len = get_varint(b, pos)?;
            Value::Blob { hash, len }
        }
        other => return Err(TypeError::Encoding(format!("unknown tag {other:#x}"))),
    })
}

/// Read a top-level field of an encoded map without decoding the rest.
/// Linear in the number of fields (keys are compared in order), but each
/// non-matching value is skipped via the offset table rather than decoded.
pub fn get_field(b: &[u8], name: &str) -> Result<Option<Value>> {
    let mut pos = 0;
    if b.first() != Some(&T_MAP) {
        return Ok(None);
    }
    pos += 1;
    let n = get_varint(b, &mut pos)? as usize;
    let table = pos;
    let base = table + 4 * n;
    for i in 0..n {
        let off = u32::from_le_bytes(b[table + 4 * i..table + 4 * i + 4].try_into().unwrap()) as usize;
        let mut p = base + off;
        let kl = get_varint(b, &mut p)? as usize;
        let k = take(b, &mut p, kl)?;
        if k == name.as_bytes() {
            return Ok(Some(decode_at(b, &mut p)?));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    #[test]
    fn roundtrip() {
        let s = r#"{"a":1,"b":-2.5,"c":"héllo","d":{"$date":"2026-12-22T10:00:00Z"},"e":{"$uuid":"6ba7b810-9dad-11d1-80b4-00c04fd430c8"},"f":{"$bytes":"AQID"},"g":{"$ref":{"coll":"users","id":"u1"}},"h":{"$vector":[1.0,2.0]},"i":{"$geo":{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]]}},"j":[1,{"k":null},true,false],"l":{"$duration":"30m"},"m":{"$blob":{"hash":"0000000000000000000000000000000000000000000000000000000000000000","len":5}}}"#;
        let v = json::parse(s).unwrap();
        let b = encode(&v);
        assert_eq!(decode(&b).unwrap(), v);
        assert_eq!(get_field(&b, "c").unwrap(), Some(Value::Text("héllo".into())));
        assert_eq!(get_field(&b, "zz").unwrap(), None);
        assert_eq!(unzigzag(zigzag(-12345)), -12345);
        assert_eq!(unzigzag(zigzag(i64::MIN)), i64::MIN);
    }
}
