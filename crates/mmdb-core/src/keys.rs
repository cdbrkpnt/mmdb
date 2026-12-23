//! Key layout of the kernel key space. All encodings are prefix-free so
//! that versioned internal keys never collide.

use mmdb_types::key;
use mmdb_types::Value;

pub const P_CATALOG: u8 = 0x00;
pub const P_DOC: u8 = 0x01;
pub const P_INDEX: u8 = 0x02;
pub const P_ADJ: u8 = 0x03;
pub const P_TEXT: u8 = 0x05;
pub const P_TEXT_LEN: u8 = 0x06;
pub const P_TEXT_STATS: u8 = 0x07;
pub const P_CHANGES: u8 = 0x08;
pub const P_OPLOG: u8 = 0x09;
pub const P_CRDT_META: u8 = 0x0A;
pub const P_BLOB_REF: u8 = 0x0C;
pub const P_TTL: u8 = 0x0D;

pub const CAT_COLLECTION: u8 = 1;
pub const CAT_INDEX: u8 = 2;
pub const CAT_SHAPE: u8 = 3;
pub const CAT_META: u8 = 4;
pub const CAT_LIVE: u8 = 5;

pub fn catalog(kind: u8, name: &[u8]) -> Vec<u8> {
    let mut k = vec![P_CATALOG, kind];
    k.extend_from_slice(name);
    k
}
pub fn catalog_prefix(kind: u8) -> Vec<u8> {
    vec![P_CATALOG, kind]
}
pub fn shape_key(coll: u32, fingerprint: u64) -> Vec<u8> {
    let mut k = vec![P_CATALOG, CAT_SHAPE];
    k.extend_from_slice(&coll.to_be_bytes());
    k.extend_from_slice(&fingerprint.to_be_bytes());
    k
}
pub fn shape_prefix(coll: u32) -> Vec<u8> {
    let mut k = vec![P_CATALOG, CAT_SHAPE];
    k.extend_from_slice(&coll.to_be_bytes());
    k
}

pub fn doc_prefix(coll: u32) -> Vec<u8> {
    let mut k = vec![P_DOC];
    k.extend_from_slice(&coll.to_be_bytes());
    k
}
pub fn doc_key(coll: u32, id: &Value) -> Vec<u8> {
    let mut k = doc_prefix(coll);
    key::encode_into(id, &mut k);
    k
}
/// Recover the `_id` from a document key.
pub fn doc_id_from_key(k: &[u8]) -> Option<Value> {
    if k.len() < 5 || k[0] != P_DOC {
        return None;
    }
    key::decode(&k[5..]).ok()
}

pub fn index_prefix(index: u32) -> Vec<u8> {
    let mut k = vec![P_INDEX];
    k.extend_from_slice(&index.to_be_bytes());
    k
}
pub fn index_key(index: u32, values: &[Value], id: &Value) -> Vec<u8> {
    let mut k = index_prefix(index);
    for v in values {
        key::encode_into(v, &mut k);
    }
    key::encode_into(id, &mut k);
    k
}
/// Prefix for an index lookup on the leading `values`.
pub fn index_lookup_prefix(index: u32, values: &[Value]) -> Vec<u8> {
    let mut k = index_prefix(index);
    for v in values {
        key::encode_into(v, &mut k);
    }
    k
}
/// Decode the trailing `_id` from an index key given the number of indexed values.
pub fn index_entry_id(k: &[u8], n_values: usize) -> Option<Value> {
    let mut pos = 5;
    for _ in 0..n_values {
        key::decode_at(k, &mut pos).ok()?;
    }
    key::decode_at(k, &mut pos).ok()
}
pub fn index_entry_values(k: &[u8], n_values: usize) -> Option<(Vec<Value>, Value)> {
    let mut pos = 5;
    let mut vals = Vec::with_capacity(n_values);
    for _ in 0..n_values {
        vals.push(key::decode_at(k, &mut pos).ok()?);
    }
    let id = key::decode_at(k, &mut pos).ok()?;
    Some((vals, id))
}

/// Reverse adjacency: who points at (target_coll, target_id)?
pub fn adj_prefix(target_coll: u32, target_id: &Value) -> Vec<u8> {
    let mut k = vec![P_ADJ];
    k.extend_from_slice(&target_coll.to_be_bytes());
    key::encode_into(target_id, &mut k);
    k
}
pub fn adj_key(target_coll: u32, target_id: &Value, source_coll: u32, path: &str, source_id: &Value) -> Vec<u8> {
    let mut k = adj_prefix(target_coll, target_id);
    k.extend_from_slice(&source_coll.to_be_bytes());
    key::encode_into(&Value::Text(path.to_string()), &mut k);
    key::encode_into(source_id, &mut k);
    k
}
/// Decode (source_coll, path, source_id) from an adjacency key.
pub fn adj_decode(k: &[u8]) -> Option<(u32, String, Value)> {
    let mut pos = 5;
    key::decode_at(k, &mut pos).ok()?; // target id
    let sc = u32::from_be_bytes(k.get(pos..pos + 4)?.try_into().ok()?);
    pos += 4;
    let path = match key::decode_at(k, &mut pos).ok()? {
        Value::Text(s) => s,
        _ => return None,
    };
    let sid = key::decode_at(k, &mut pos).ok()?;
    Some((sc, path, sid))
}

pub fn text_prefix(index: u32) -> Vec<u8> {
    let mut k = vec![P_TEXT];
    k.extend_from_slice(&index.to_be_bytes());
    k
}
pub fn text_term_prefix(index: u32, term: &str) -> Vec<u8> {
    let mut k = text_prefix(index);
    key::encode_into(&Value::Text(term.to_string()), &mut k);
    k
}
pub fn text_key(index: u32, term: &str, id: &Value) -> Vec<u8> {
    let mut k = text_term_prefix(index, term);
    key::encode_into(id, &mut k);
    k
}
pub fn text_len_key(index: u32, id: &Value) -> Vec<u8> {
    let mut k = vec![P_TEXT_LEN];
    k.extend_from_slice(&index.to_be_bytes());
    key::encode_into(id, &mut k);
    k
}
pub fn text_stats_key(index: u32) -> Vec<u8> {
    let mut k = vec![P_TEXT_STATS];
    k.extend_from_slice(&index.to_be_bytes());
    k
}

pub fn change_prefix() -> Vec<u8> {
    vec![P_CHANGES]
}
pub fn change_key(ts: u64, coll: u32, id: &Value) -> Vec<u8> {
    let mut k = vec![P_CHANGES];
    k.extend_from_slice(&ts.to_be_bytes());
    k.extend_from_slice(&coll.to_be_bytes());
    key::encode_into(id, &mut k);
    k
}
pub fn change_from(ts: u64) -> Vec<u8> {
    let mut k = vec![P_CHANGES];
    k.extend_from_slice(&ts.to_be_bytes());
    k
}
pub fn change_decode(k: &[u8]) -> Option<(u64, u32, Value)> {
    let ts = u64::from_be_bytes(k.get(1..9)?.try_into().ok()?);
    let coll = u32::from_be_bytes(k.get(9..13)?.try_into().ok()?);
    let mut pos = 13;
    let id = key::decode_at(k, &mut pos).ok()?;
    Some((ts, coll, id))
}

pub fn oplog_actor_prefix(actor: &[u8; 16]) -> Vec<u8> {
    let mut k = vec![P_OPLOG];
    k.extend_from_slice(actor);
    k
}
pub fn oplog_key(actor: &[u8; 16], hlc: u64, seq: u32) -> Vec<u8> {
    let mut k = oplog_actor_prefix(actor);
    k.extend_from_slice(&hlc.to_be_bytes());
    k.extend_from_slice(&seq.to_be_bytes());
    k
}
pub fn oplog_from(actor: &[u8; 16], hlc_exclusive: u64) -> Vec<u8> {
    let mut k = oplog_actor_prefix(actor);
    k.extend_from_slice(&hlc_exclusive.saturating_add(1).to_be_bytes());
    k
}
pub fn oplog_decode(k: &[u8]) -> Option<([u8; 16], u64, u32)> {
    let actor: [u8; 16] = k.get(1..17)?.try_into().ok()?;
    let hlc = u64::from_be_bytes(k.get(17..25)?.try_into().ok()?);
    let seq = u32::from_be_bytes(k.get(25..29)?.try_into().ok()?);
    Some((actor, hlc, seq))
}

pub fn crdt_meta_key(coll: u32, id: &Value) -> Vec<u8> {
    let mut k = vec![P_CRDT_META];
    k.extend_from_slice(&coll.to_be_bytes());
    key::encode_into(id, &mut k);
    k
}

pub fn blob_ref_key(hash: &[u8; 32]) -> Vec<u8> {
    let mut k = vec![P_BLOB_REF];
    k.extend_from_slice(hash);
    k
}

pub fn ttl_prefix(coll: u32) -> Vec<u8> {
    let mut k = vec![P_TTL];
    k.extend_from_slice(&coll.to_be_bytes());
    k
}
pub fn ttl_key(coll: u32, expires_ns: i64, id: &Value) -> Vec<u8> {
    let mut k = ttl_prefix(coll);
    k.extend_from_slice(&(expires_ns as u64 ^ (1 << 63)).to_be_bytes());
    key::encode_into(id, &mut k);
    k
}
pub fn ttl_decode(k: &[u8]) -> Option<(i64, Value)> {
    let e = (u64::from_be_bytes(k.get(5..13)?.try_into().ok()?) ^ (1 << 63)) as i64;
    let mut pos = 13;
    let id = key::decode_at(k, &mut pos).ok()?;
    Some((e, id))
}

pub fn prefix_end(p: &[u8]) -> Vec<u8> {
    key::prefix_end(p)
}

/// Which collection a user key belongs to, when it is collection-scoped.
pub fn collection_of(k: &[u8]) -> Option<u32> {
    match k.first()? {
        &P_DOC | &P_CRDT_META | &P_TTL => Some(u32::from_be_bytes(k.get(1..5)?.try_into().ok()?)),
        _ => None,
    }
}
