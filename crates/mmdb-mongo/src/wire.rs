//! Message framing: MsgHeader, OP_MSG (2013), OP_QUERY (2004), OP_REPLY (1).

use std::sync::atomic::{AtomicI32, Ordering};

use mmdb_types::Document;

use crate::bson;

pub const OP_REPLY: i32 = 1;
pub const OP_QUERY: i32 = 2004;
pub const OP_MSG: i32 = 2013;

static RESPONSE_IDS: AtomicI32 = AtomicI32::new(1000);

#[derive(Debug)]
pub enum OpCode {
    Msg,
    Query,
    Other(i32),
}

#[derive(Debug)]
pub struct Message {
    pub request_id: i32,
    pub response_to: i32,
    pub op: OpCode,
}

impl Message {
    pub fn parse(header: &[u8; 16], _body: &[u8]) -> anyhow::Result<Message> {
        let request_id = i32::from_le_bytes(header[4..8].try_into().unwrap());
        let response_to = i32::from_le_bytes(header[8..12].try_into().unwrap());
        let code = i32::from_le_bytes(header[12..16].try_into().unwrap());
        let op = match code {
            OP_MSG => OpCode::Msg,
            OP_QUERY => OpCode::Query,
            other => OpCode::Other(other),
        };
        Ok(Message { request_id, response_to, op })
    }
}

fn header(len: usize, request_id: i32, response_to: i32, op: i32) -> Vec<u8> {
    let mut h = Vec::with_capacity(16 + len);
    h.extend_from_slice(&((len + 16) as i32).to_le_bytes());
    h.extend_from_slice(&request_id.to_le_bytes());
    h.extend_from_slice(&response_to.to_le_bytes());
    h.extend_from_slice(&op.to_le_bytes());
    h
}

/// Parse an OP_MSG body: returns the command document (section kind 0,
/// with kind-1 document sequences merged in as arrays), the raw sequences,
/// and the `moreToCome` flag.
pub fn parse_op_msg(body: &[u8]) -> anyhow::Result<(Document, Vec<(String, Vec<Document>)>, bool)> {
    let (cmd, seqs, more, _) = parse_op_msg_named(body)?;
    Ok((cmd, seqs, more))
}

/// Like [`parse_op_msg`] but also returns the command name (the first key
/// of the body document, which BSON preserves and `Document` does not).
pub fn parse_op_msg_named(body: &[u8]) -> anyhow::Result<(Document, Vec<(String, Vec<Document>)>, bool, Option<String>)> {
    if body.len() < 4 {
        anyhow::bail!("short OP_MSG");
    }
    let flags = u32::from_le_bytes(body[0..4].try_into().unwrap());
    let checksum_present = flags & 1 != 0;
    let more_to_come = flags & 2 != 0;
    let end = if checksum_present { body.len().saturating_sub(4) } else { body.len() };
    let mut pos = 4;
    let mut command: Option<Document> = None;
    let mut first_key: Option<String> = None;
    let mut sequences: Vec<(String, Vec<Document>)> = Vec::new();
    while pos < end {
        let kind = body[pos];
        pos += 1;
        match kind {
            0 => {
                first_key = bson::first_key(&body[pos..end]);
                let (doc, used) = bson::decode_doc(&body[pos..end])?;
                pos += used;
                command = Some(doc);
            }
            1 => {
                let size = i32::from_le_bytes(body.get(pos..pos + 4).ok_or_else(|| anyhow::anyhow!("short section"))?.try_into().unwrap()) as usize;
                let sec_end = pos + size;
                if sec_end > end {
                    anyhow::bail!("section overflows message");
                }
                let mut p = pos + 4;
                let name_end = body[p..sec_end].iter().position(|b| *b == 0).ok_or_else(|| anyhow::anyhow!("unterminated identifier"))?;
                let ident = String::from_utf8_lossy(&body[p..p + name_end]).to_string();
                p += name_end + 1;
                let mut docs = Vec::new();
                while p < sec_end {
                    let (doc, used) = bson::decode_doc(&body[p..sec_end])?;
                    p += used;
                    docs.push(doc);
                }
                sequences.push((ident, docs));
                pos = sec_end;
            }
            other => anyhow::bail!("unknown OP_MSG section kind {other}"),
        }
    }
    let mut cmd = command.ok_or_else(|| anyhow::anyhow!("OP_MSG without a body section"))?;
    for (ident, docs) in &sequences {
        cmd.entry(ident.clone()).or_insert_with(|| mmdb_types::Value::Array(docs.iter().cloned().map(mmdb_types::Value::Map).collect()));
    }
    Ok((cmd, sequences, more_to_come, first_key))
}

/// Parse an OP_QUERY body: (full collection name, query document, first key).
pub fn parse_op_query(body: &[u8]) -> anyhow::Result<(String, Document, Option<String>)> {
    if body.len() < 4 {
        anyhow::bail!("short OP_QUERY");
    }
    let mut pos = 4; // flags
    let name_end = body[pos..].iter().position(|b| *b == 0).ok_or_else(|| anyhow::anyhow!("unterminated collection name"))?;
    let coll = String::from_utf8_lossy(&body[pos..pos + name_end]).to_string();
    pos += name_end + 1;
    pos += 8; // numberToSkip, numberToReturn
    let mut first = bson::first_key(&body[pos..]);
    let (query, _) = bson::decode_doc(&body[pos..])?;
    // mongosh wraps the handshake as {"$query": {...}} on old servers; unwrap.
    let query = match query.get("$query") {
        Some(mmdb_types::Value::Map(inner)) => {
            first = None;
            inner.clone()
        }
        _ => query,
    };
    Ok((coll, query, first))
}

pub fn build_op_msg(response_to: i32, reply: &Document) -> Vec<u8> {
    let doc = bson::encode_reply(reply);
    let mut out = header(4 + 1 + doc.len(), RESPONSE_IDS.fetch_add(1, Ordering::Relaxed), response_to, OP_MSG);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(0);
    out.extend_from_slice(&doc);
    out
}

pub fn build_op_reply(response_to: i32, reply: &Document) -> Vec<u8> {
    let doc = bson::encode_reply(reply);
    let mut out = header(4 + 8 + 4 + 4 + doc.len(), RESPONSE_IDS.fetch_add(1, Ordering::Relaxed), response_to, OP_REPLY);
    out.extend_from_slice(&0i32.to_le_bytes()); // responseFlags
    out.extend_from_slice(&0i64.to_le_bytes()); // cursorID
    out.extend_from_slice(&0i32.to_le_bytes()); // startingFrom
    out.extend_from_slice(&1i32.to_le_bytes()); // numberReturned
    out.extend_from_slice(&doc);
    out
}

/// Build a client-side OP_MSG request (used by tests and tools). `name` is
/// the command key, written first as drivers do.
pub fn build_request(request_id: i32, name: &str, cmd: &Document) -> Vec<u8> {
    let doc = bson::encode_doc_first(cmd, name);
    let mut out = header(4 + 1 + doc.len(), request_id, 0, OP_MSG);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(0);
    out.extend_from_slice(&doc);
    out
}

/// Build a client-side OP_QUERY request on `admin.$cmd` (legacy handshake).
pub fn build_query_request(request_id: i32, collection: &str, name: &str, query: &Document) -> Vec<u8> {
    let doc = bson::encode_doc_first(query, name);
    let mut body = Vec::new();
    body.extend_from_slice(&0i32.to_le_bytes());
    body.extend_from_slice(collection.as_bytes());
    body.push(0);
    body.extend_from_slice(&0i32.to_le_bytes());
    body.extend_from_slice(&(-1i32).to_le_bytes());
    body.extend_from_slice(&doc);
    let mut out = header(body.len(), request_id, 0, OP_QUERY);
    out.extend_from_slice(&body);
    out
}
