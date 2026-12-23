//! MongoDB wire protocol compatibility for mmdb.
//!
//! Lets existing MongoDB drivers and tools (mongosh, pymongo, the Node
//! driver) talk to an mmdb engine for the common subset: CRUD, aggregate,
//! indexes, collections, and the handshake commands drivers send. mmdb has
//! a single namespace: the database part of `db.collection` is ignored,
//! except for `admin`/`local`/`config` administrative commands.
//!
//! Type mapping (see [`bson`]): ObjectId values become 24-character hex
//! strings; a string of exactly 24 hex characters stored in a top-level
//! `_id` is sent back to drivers as an ObjectId. mmdb-specific types
//! (refs, vectors, geometry, blobs, durations) travel as their extended
//! JSON tagged documents.
#![allow(clippy::type_complexity)]

pub mod auth;
pub mod bson;
pub mod commands;
pub mod cursors;
pub mod wire;

pub use auth::MongoAuth;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use mmdb_core::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use wire::{Message, OpCode};

pub const VERSION: &str = "7.0.0-mmdb";

static CONNECTION_IDS: AtomicI32 = AtomicI32::new(1);

/// Serve the MongoDB wire protocol on `addr` until the task is cancelled.
/// With `auth`, clients must authenticate with SCRAM-SHA-256 before any
/// command other than the handshake set; without it, any `saslStart`
/// succeeds (open server).
pub async fn serve_mongo(engine: Arc<Engine>, addr: SocketAddr, auth: Option<MongoAuth>) -> anyhow::Result<()> {
    let listener = TcpListener::bind(addr).await?;
    eprintln!("mmdb mongo wire listening on mongodb://{}", listener.local_addr()?);
    serve_on(engine, listener, auth).await
}

/// Serve on an already-bound listener (used by tests to pick a free port).
pub async fn serve_on(engine: Arc<Engine>, listener: TcpListener, auth: Option<MongoAuth>) -> anyhow::Result<()> {
    let auth = auth.map(|a| Arc::new(auth::AuthState::new(&a)));
    loop {
        let (stream, peer) = listener.accept().await?;
        let engine = engine.clone();
        let auth = auth.clone();
        tokio::spawn(async move {
            let conn_id = CONNECTION_IDS.fetch_add(1, Ordering::Relaxed);
            if let Err(e) = handle_connection(engine, stream, peer, conn_id, auth).await {
                if e.downcast_ref::<std::io::Error>().map(|io| io.kind() == std::io::ErrorKind::UnexpectedEof).unwrap_or(false) {
                    return;
                }
                eprintln!("mmdb mongo: connection {peer}: {e}");
            }
        });
    }
}

async fn handle_connection(
    engine: Arc<Engine>,
    mut stream: TcpStream,
    peer: SocketAddr,
    conn_id: i32,
    auth: Option<Arc<auth::AuthState>>,
) -> anyhow::Result<()> {
    let _ = stream.set_nodelay(true);
    let ctx = commands::Ctx { engine, peer: peer.to_string(), connection_id: conn_id, auth, conn: std::sync::Mutex::new(commands::ConnState::default()) };
    loop {
        let mut header = [0u8; 16];
        stream.read_exact(&mut header).await?;
        let len = i32::from_le_bytes(header[0..4].try_into().unwrap());
        if !(16..=48_000_000).contains(&len) {
            anyhow::bail!("bad message length {len}");
        }
        let mut body = vec![0u8; (len - 16) as usize];
        stream.read_exact(&mut body).await?;
        let msg = Message::parse(&header, &body)?;
        let request_id = msg.request_id;
        match msg.op {
            OpCode::Msg => {
                let (cmd, sequences, more_to_come, name) = wire::parse_op_msg_named(&body)?;
                let reply = commands::dispatch(&ctx, name, cmd, sequences).await;
                if more_to_come {
                    continue; // fire-and-forget: the client does not want a reply
                }
                let out = wire::build_op_msg(request_id, &reply);
                stream.write_all(&out).await?;
            }
            OpCode::Query => {
                let (_collection, query, name) = wire::parse_op_query(&body)?;
                // Legacy handshake: the command is the query document on `$cmd`.
                let reply = commands::dispatch(&ctx, name, query, Vec::new()).await;
                let out = wire::build_op_reply(request_id, &reply);
                stream.write_all(&out).await?;
            }
            OpCode::Other(code) => {
                let reply = commands::error_doc(&format!("unsupported opcode {code}"), 2, "BadValue");
                let out = wire::build_op_msg(request_id, &reply);
                stream.write_all(&out).await?;
            }
        }
        stream.flush().await?;
        let _ = msg.response_to;
    }
}
