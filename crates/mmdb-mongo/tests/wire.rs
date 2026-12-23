use std::sync::Arc;

use mmdb_core::{Engine, EngineOptions};
use mmdb_mongo::{bson, wire};
use mmdb_types::{doc, Document, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn roundtrip(stream: &mut TcpStream, id: i32, cmd: &Document) -> Document {
    // the command name is the first key of the pairs the test built (see `m`)
    let name = cmd.get("__name").and_then(|n| n.as_str()).unwrap().to_string();
    let mut cmd = cmd.clone();
    cmd.remove("__name");
    let msg = wire::build_request(id, &name, &cmd);
    stream.write_all(&msg).await.unwrap();
    let mut header = [0u8; 16];
    stream.read_exact(&mut header).await.unwrap();
    let len = i32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    assert_eq!(i32::from_le_bytes(header[8..12].try_into().unwrap()), id, "responseTo must echo requestID");
    assert_eq!(i32::from_le_bytes(header[12..16].try_into().unwrap()), wire::OP_MSG);
    let mut body = vec![0u8; len - 16];
    stream.read_exact(&mut body).await.unwrap();
    let (reply, _, _) = wire::parse_op_msg(&body).unwrap();
    reply
}

fn m(pairs: Vec<(&str, Value)>) -> Document {
    let mut d = Document::new();
    d.insert("__name".into(), Value::Text(pairs[0].0.to_string()));
    for (k, v) in pairs {
        d.insert(k.to_string(), v);
    }
    d
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speaks_op_msg_and_op_query() {
    let dir = std::env::temp_dir().join(format!("mmdb-mongo-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let engine = Arc::new(Engine::open(&dir, EngineOptions::default()).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let e2 = engine.clone();
    tokio::spawn(async move {
        let _ = mmdb_mongo::serve_on(e2, listener, None).await;
    });
    let mut s = TcpStream::connect(addr).await.unwrap();

    // legacy OP_QUERY handshake
    let q = wire::build_query_request(1, "admin.$cmd", "isMaster", &Document::from([("isMaster".to_string(), Value::Int(1))]));
    s.write_all(&q).await.unwrap();
    let mut header = [0u8; 16];
    s.read_exact(&mut header).await.unwrap();
    let len = i32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    assert_eq!(i32::from_le_bytes(header[12..16].try_into().unwrap()), wire::OP_REPLY);
    let mut body = vec![0u8; len - 16];
    s.read_exact(&mut body).await.unwrap();
    let (reply, _) = bson::decode_doc(&body[20..]).unwrap();
    assert_eq!(reply.get("ismaster"), Some(&Value::Bool(true)));
    assert_eq!(reply.get("maxWireVersion"), Some(&Value::Int(17)));

    // hello over OP_MSG
    let r = roundtrip(&mut s, 2, &m(vec![("hello", Value::Int(1)), ("$db", "admin".into())])).await;
    assert_eq!(r.get("ok"), Some(&Value::Float(1.0)));
    assert_eq!(r.get("isWritablePrimary"), Some(&Value::Bool(true)));

    // insert with a document sequence-less body
    let docs = Value::Array(vec![
        Value::Map(doc! {"_id" => "507f1f77bcf86cd799439011", "name" => "Ada", "age" => 36i64}),
        Value::Map(doc! {"_id" => "u2", "name" => "Grace", "age" => 45i64}),
    ]);
    let r = roundtrip(&mut s, 3, &m(vec![("insert", "users".into()), ("documents", docs), ("$db", "test".into())])).await;
    assert_eq!(r.get("n"), Some(&Value::Int(2)), "{r:?}");
    // duplicate -> writeErrors with 11000
    let r =
        roundtrip(&mut s, 4, &m(vec![("insert", "users".into()), ("documents", Value::Array(vec![Value::Map(doc! {"_id" => "u2"})])), ("$db", "test".into())]))
            .await;
    assert_eq!(r.get("n"), Some(&Value::Int(0)));
    let we = r.get("writeErrors").and_then(|w| w.as_array()).unwrap();
    assert_eq!(we[0].as_map().unwrap().get("code"), Some(&Value::Int(11000)));

    // find with filter, sort, projection
    let r = roundtrip(
        &mut s,
        5,
        &m(vec![
            ("find", "users".into()),
            ("filter", Value::Map(doc! {"age" => Value::Map(doc! {"$gte" => 30i64})})),
            ("sort", Value::Map(doc! {"age" => -1i64})),
            ("projection", Value::Map(doc! {"name" => 1i64})),
            ("$db", "test".into()),
        ]),
    )
    .await;
    let cur = r.get("cursor").and_then(|c| c.as_map()).unwrap();
    assert_eq!(cur.get("id"), Some(&Value::Int(0)));
    assert_eq!(cur.get("ns"), Some(&Value::Text("test.users".into())));
    let batch = cur.get("firstBatch").and_then(|b| b.as_array()).unwrap();
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0].as_map().unwrap().get("name"), Some(&Value::Text("Grace".into())));
    // the ObjectId-shaped _id came back as 24 hex chars (encoded on the wire as ObjectId)
    assert_eq!(batch[1].as_map().unwrap().get("_id"), Some(&Value::Text("507f1f77bcf86cd799439011".into())));

    // update with upsert
    let updates = Value::Array(vec![
        Value::Map(doc! {"q" => Value::Map(doc! {"_id" => "u2"}), "u" => Value::Map(doc! {"$inc" => Value::Map(doc! {"age" => 1i64})})}),
        Value::Map(doc! {"q" => Value::Map(doc! {"_id" => "u3"}), "u" => Value::Map(doc! {"$set" => Value::Map(doc! {"name" => "Linus"})}), "upsert" => true}),
    ]);
    let r = roundtrip(&mut s, 6, &m(vec![("update", "users".into()), ("updates", updates), ("$db", "test".into())])).await;
    assert_eq!(r.get("n"), Some(&Value::Int(2)), "{r:?}");
    assert_eq!(r.get("nModified"), Some(&Value::Int(1)));
    assert_eq!(r.get("upserted").and_then(|u| u.as_array()).map(|a| a.len()), Some(1));

    // aggregate
    let pipeline = Value::Array(vec![Value::Map(doc! {"$group" => Value::Map(doc! {"_id" => Value::Null, "total" => Value::Map(doc! {"$sum" => "$age"})})})]);
    let r =
        roundtrip(&mut s, 7, &m(vec![("aggregate", "users".into()), ("pipeline", pipeline), ("cursor", Value::Map(Document::new())), ("$db", "test".into())]))
            .await;
    let batch = r.get("cursor").and_then(|c| c.as_map()).and_then(|c| c.get("firstBatch")).and_then(|b| b.as_array()).unwrap();
    assert_eq!(batch[0].as_map().unwrap().get("total").and_then(|t| t.as_f64()), Some(82.0));

    // count, distinct
    let r = roundtrip(
        &mut s,
        8,
        &m(vec![("count", "users".into()), ("query", Value::Map(doc! {"age" => Value::Map(doc! {"$exists" => true})})), ("$db", "test".into())]),
    )
    .await;
    assert_eq!(r.get("n"), Some(&Value::Int(2)));
    let r = roundtrip(&mut s, 9, &m(vec![("distinct", "users".into()), ("key", "name".into()), ("$db", "test".into())])).await;
    assert_eq!(r.get("values").and_then(|v| v.as_array()).map(|a| a.len()), Some(3), "{r:?}");

    // createIndexes + listIndexes
    let idx = Value::Array(vec![Value::Map(doc! {"key" => Value::Map(doc! {"name" => 1i64}), "name" => "name_1", "unique" => true})]);
    let r = roundtrip(&mut s, 10, &m(vec![("createIndexes", "users".into()), ("indexes", idx), ("$db", "test".into())])).await;
    assert_eq!(r.get("ok"), Some(&Value::Float(1.0)), "{r:?}");
    assert_eq!(r.get("numIndexesAfter"), Some(&Value::Int(2)));
    let r = roundtrip(&mut s, 11, &m(vec![("listIndexes", "users".into()), ("$db", "test".into())])).await;
    let batch = r.get("cursor").and_then(|c| c.as_map()).and_then(|c| c.get("firstBatch")).and_then(|b| b.as_array()).unwrap();
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[1].as_map().unwrap().get("unique"), Some(&Value::Bool(true)));

    // listCollections, delete, drop, unknown command
    let r = roundtrip(&mut s, 12, &m(vec![("listCollections", Value::Int(1)), ("$db", "test".into())])).await;
    let batch = r.get("cursor").and_then(|c| c.as_map()).and_then(|c| c.get("firstBatch")).and_then(|b| b.as_array()).unwrap();
    assert!(batch.iter().any(|c| c.as_map().unwrap().get("name") == Some(&Value::Text("users".into()))));
    let r = roundtrip(
        &mut s,
        13,
        &m(vec![
            ("delete", "users".into()),
            ("deletes", Value::Array(vec![Value::Map(doc! {"q" => Value::Map(doc! {"_id" => "u3"}), "limit" => 1i64})])),
            ("$db", "test".into()),
        ]),
    )
    .await;
    assert_eq!(r.get("n"), Some(&Value::Int(1)));
    let r = roundtrip(&mut s, 14, &m(vec![("bogusCommand", Value::Int(1)), ("$db", "test".into())])).await;
    assert_eq!(r.get("code"), Some(&Value::Int(59)));
    let r = roundtrip(&mut s, 15, &m(vec![("drop", "users".into()), ("$db", "test".into())])).await;
    assert_eq!(r.get("ok"), Some(&Value::Float(1.0)));
    let _ = std::fs::remove_dir_all(&dir);
}

fn cursor_of(r: &Document) -> (i64, Vec<Value>, &'static str) {
    let c = r.get("cursor").and_then(|c| c.as_map()).unwrap_or_else(|| panic!("no cursor in {r:?}"));
    let id = c.get("id").and_then(|i| i.as_i64()).unwrap();
    if let Some(b) = c.get("firstBatch").and_then(|b| b.as_array()) {
        return (id, b.clone(), "firstBatch");
    }
    (id, c.get("nextBatch").and_then(|b| b.as_array()).cloned().unwrap_or_default(), "nextBatch")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursors_page_with_get_more_and_pipeline_updates_work() {
    let dir = std::env::temp_dir().join(format!("mmdb-mongo-cursor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let engine = Arc::new(Engine::open(&dir, EngineOptions::default()).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let e2 = engine.clone();
    tokio::spawn(async move {
        let _ = mmdb_mongo::serve_on(e2, listener, None).await;
    });
    let mut s = TcpStream::connect(addr).await.unwrap();
    let docs: Vec<Value> = (0..350i64).map(|i| Value::Map(doc! {"_id" => i, "v" => i * 2})).collect();
    let r = roundtrip(&mut s, 1, &m(vec![("insert", "nums".into()), ("documents", Value::Array(docs)), ("$db", "test".into())])).await;
    assert_eq!(r.get("n"), Some(&Value::Int(350)), "{r:?}");

    let r = roundtrip(
        &mut s,
        2,
        &m(vec![("find", "nums".into()), ("sort", Value::Map(doc! {"_id" => 1i64})), ("batchSize", Value::Int(100)), ("$db", "test".into())]),
    )
    .await;
    let (id, b1, key) = cursor_of(&r);
    assert_eq!((b1.len(), key), (100, "firstBatch"));
    assert_ne!(id, 0);
    let mut total = b1.len();
    let mut cur = id;
    let mut req_id = 3;
    while cur != 0 {
        let r = roundtrip(
            &mut s,
            req_id,
            &m(vec![("getMore", Value::Int(cur)), ("collection", "nums".into()), ("batchSize", Value::Int(100)), ("$db", "test".into())]),
        )
        .await;
        let (next, b, key) = cursor_of(&r);
        assert_eq!(key, "nextBatch");
        total += b.len();
        cur = next;
        req_id += 1;
        assert!(req_id < 20, "cursor never exhausted");
    }
    assert_eq!(total, 350);
    // exhausted cursor is gone
    let r = roundtrip(&mut s, req_id, &m(vec![("getMore", Value::Int(id)), ("collection", "nums".into()), ("$db", "test".into())])).await;
    assert_eq!(r.get("code"), Some(&Value::Int(43)));
    // killCursors releases an open cursor; singleBatch never opens one
    let r = roundtrip(&mut s, 30, &m(vec![("find", "nums".into()), ("batchSize", Value::Int(10)), ("$db", "test".into())])).await;
    let (id, _, _) = cursor_of(&r);
    let r = roundtrip(
        &mut s,
        31,
        &m(vec![("killCursors", "nums".into()), ("cursors", Value::Array(vec![Value::Int(id), Value::Int(12345)])), ("$db", "test".into())]),
    )
    .await;
    assert_eq!(r.get("cursorsKilled"), Some(&Value::Array(vec![Value::Int(id)])));
    assert_eq!(r.get("cursorsNotFound"), Some(&Value::Array(vec![Value::Int(12345)])));
    let r = roundtrip(&mut s, 32, &m(vec![("find", "nums".into()), ("batchSize", Value::Int(10)), ("singleBatch", Value::Bool(true)), ("$db", "test".into())]))
        .await;
    assert_eq!(cursor_of(&r).0, 0);
    // aggregate also pages
    let r = roundtrip(
        &mut s,
        33,
        &m(vec![
            ("aggregate", "nums".into()),
            ("pipeline", Value::Array(vec![Value::Map(doc! {"$match" => Value::Map(doc! {"v" => Value::Map(doc! {"$gte" => 600i64})})})])),
            ("cursor", Value::Map(doc! {"batchSize" => 20i64})),
            ("$db", "test".into()),
        ]),
    )
    .await;
    let (aid, b, _) = cursor_of(&r);
    assert_eq!(b.len(), 20);
    assert_ne!(aid, 0);

    // pipeline-form update
    let updates = Value::Array(vec![Value::Map(doc! {
        "q" => Value::Map(doc! {"_id" => Value::Map(doc! {"$lt" => 3i64})}),
        "u" => Value::Array(vec![Value::Map(doc! {"$set" => Value::Map(doc! {"w" => Value::Map(doc! {"$add" => Value::Array(vec!["$v".into(), 1i64.into()])})})})]),
        "multi" => true
    })]);
    let r = roundtrip(&mut s, 34, &m(vec![("update", "nums".into()), ("updates", updates), ("$db", "test".into())])).await;
    assert_eq!(r.get("n"), Some(&Value::Int(3)), "{r:?}");
    assert_eq!(r.get("nModified"), Some(&Value::Int(3)));
    let r = roundtrip(&mut s, 35, &m(vec![("find", "nums".into()), ("filter", Value::Map(doc! {"_id" => 2i64})), ("$db", "test".into())])).await;
    let (_, b, _) = cursor_of(&r);
    assert_eq!(b[0].as_map().unwrap().get("w"), Some(&Value::Int(5)));
    // pipeline upsert
    let updates = Value::Array(vec![Value::Map(doc! {
        "q" => Value::Map(doc! {"_id" => 999i64, "tag" => "new"}),
        "u" => Value::Array(vec![Value::Map(doc! {"$set" => Value::Map(doc! {"w" => 1i64})})]),
        "upsert" => true
    })]);
    let r = roundtrip(&mut s, 36, &m(vec![("update", "nums".into()), ("updates", updates), ("$db", "test".into())])).await;
    assert_eq!(r.get("upserted").and_then(|u| u.as_array()).map(|a| a.len()), Some(1), "{r:?}");
    let r = roundtrip(&mut s, 37, &m(vec![("find", "nums".into()), ("filter", Value::Map(doc! {"_id" => 999i64})), ("$db", "test".into())])).await;
    let d = cursor_of(&r).1[0].as_map().cloned().unwrap();
    assert_eq!(d.get("tag"), Some(&Value::Text("new".into())));
    assert_eq!(d.get("w"), Some(&Value::Int(1)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scram_sha256_authentication_gates_commands() {
    use mmdb_mongo::MongoAuth;
    let dir = std::env::temp_dir().join(format!("mmdb-mongo-auth-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let engine = Arc::new(Engine::open(&dir, EngineOptions::default()).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let e2 = engine.clone();
    tokio::spawn(async move {
        let _ = mmdb_mongo::serve_on(e2, listener, Some(MongoAuth { users: vec![("alice".into(), "s3cret".into())] })).await;
    });
    let mut s = TcpStream::connect(addr).await.unwrap();
    // handshake allowed, data command refused
    let r = roundtrip(&mut s, 1, &m(vec![("hello", Value::Int(1)), ("saslSupportedMechs", "admin.alice".into()), ("$db", "admin".into())])).await;
    assert_eq!(r.get("saslSupportedMechs"), Some(&Value::Array(vec![Value::Text("SCRAM-SHA-256".into())])));
    let r = roundtrip(&mut s, 2, &m(vec![("find", "users".into()), ("$db", "test".into())])).await;
    assert_eq!(r.get("code"), Some(&Value::Int(13)), "{r:?}");
    // wrong password
    let bare = "n=alice,r=cnonceAAAAAAAAAAAAAAAA";
    let r = roundtrip(
        &mut s,
        3,
        &m(vec![
            ("saslStart", Value::Int(1)),
            ("mechanism", "SCRAM-SHA-256".into()),
            ("payload", Value::Bytes(format!("n,,{bare}").into_bytes())),
            ("$db", "admin".into()),
        ]),
    )
    .await;
    assert_eq!(r.get("done"), Some(&Value::Bool(false)), "{r:?}");
    let server_first = match r.get("payload") {
        Some(Value::Bytes(b)) => String::from_utf8(b.clone()).unwrap(),
        other => panic!("{other:?}"),
    };
    let (bad_final, _) = mmdb_mongo::auth::client_final("wrong", bare, &server_first);
    let r = roundtrip(
        &mut s,
        4,
        &m(vec![
            ("saslContinue", Value::Int(1)),
            ("conversationId", Value::Int(1)),
            ("payload", Value::Bytes(bad_final.into_bytes())),
            ("$db", "admin".into()),
        ]),
    )
    .await;
    assert_eq!(r.get("code"), Some(&Value::Int(18)), "{r:?}");
    // correct password: start, continue (proof), continue (empty) -> done
    let r = roundtrip(
        &mut s,
        5,
        &m(vec![
            ("saslStart", Value::Int(1)),
            ("mechanism", "SCRAM-SHA-256".into()),
            ("payload", Value::Bytes(format!("n,,{bare}").into_bytes())),
            ("$db", "admin".into()),
        ]),
    )
    .await;
    let server_first = match r.get("payload") {
        Some(Value::Bytes(b)) => String::from_utf8(b.clone()).unwrap(),
        other => panic!("{other:?}"),
    };
    let (client_final, expected_sig) = mmdb_mongo::auth::client_final("s3cret", bare, &server_first);
    let r = roundtrip(
        &mut s,
        6,
        &m(vec![
            ("saslContinue", Value::Int(1)),
            ("conversationId", Value::Int(1)),
            ("payload", Value::Bytes(client_final.into_bytes())),
            ("$db", "admin".into()),
        ]),
    )
    .await;
    assert_eq!(r.get("done"), Some(&Value::Bool(false)), "{r:?}");
    let server_final = match r.get("payload") {
        Some(Value::Bytes(b)) => String::from_utf8(b.clone()).unwrap(),
        other => panic!("{other:?}"),
    };
    {
        use base64::Engine as _;
        assert_eq!(server_final, format!("v={}", base64::engine::general_purpose::STANDARD.encode(expected_sig)));
    }
    let r = roundtrip(
        &mut s,
        7,
        &m(vec![("saslContinue", Value::Int(1)), ("conversationId", Value::Int(1)), ("payload", Value::Bytes(Vec::new())), ("$db", "admin".into())]),
    )
    .await;
    assert_eq!(r.get("done"), Some(&Value::Bool(true)));
    // now data commands work and connectionStatus reports the user
    let r =
        roundtrip(&mut s, 8, &m(vec![("insert", "users".into()), ("documents", Value::Array(vec![Value::Map(doc! {"_id" => "a"})])), ("$db", "test".into())]))
            .await;
    assert_eq!(r.get("n"), Some(&Value::Int(1)), "{r:?}");
    let r = roundtrip(&mut s, 9, &m(vec![("connectionStatus", Value::Int(1)), ("$db", "admin".into())])).await;
    let users = r.get("authInfo").and_then(|a| a.as_map()).and_then(|a| a.get("authenticatedUsers")).and_then(|u| u.as_array()).unwrap();
    assert_eq!(users[0].as_map().unwrap().get("user"), Some(&Value::Text("alice".into())));
    // a second connection is not authenticated
    let mut s2 = TcpStream::connect(addr).await.unwrap();
    let r = roundtrip(&mut s2, 1, &m(vec![("count", "users".into()), ("$db", "test".into())])).await;
    assert_eq!(r.get("code"), Some(&Value::Int(13)));
    let _ = std::fs::remove_dir_all(&dir);
}
