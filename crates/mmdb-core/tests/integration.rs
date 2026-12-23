//! End-to-end tests through the request API.

use mmdb_core::request::execute;
use mmdb_core::{Engine, EngineOptions};
use mmdb_kernel::StoreOptions;
use mmdb_types::{json, Value};
use serde_json::{json as j, Value as J};

fn tmp(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("mmdb-it-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn open(dir: &std::path::Path) -> Engine {
    Engine::open(
        dir,
        EngineOptions {
            store: StoreOptions {
                memtable_bytes: 1 << 20,
                cache_bytes: 8 << 20,
                l0_compaction_trigger: 3,
                segment_target_bytes: 1 << 20,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap()
}

fn run(e: &Engine, req: J) -> J {
    let v = json::from_json(&req).unwrap();
    match execute(e, &v) {
        Ok(out) => json::to_json(&out),
        Err(err) => panic!("request {req} failed: {err}"),
    }
}

fn run_err(e: &Engine, req: J) -> String {
    let v = json::from_json(&req).unwrap();
    match execute(e, &v) {
        Ok(out) => panic!("expected error for {req}, got {}", json::to_json(&out)),
        Err(err) => err.to_string(),
    }
}

#[test]
fn documents_filters_updates_and_indexes() {
    let dir = tmp("docs");
    let e = open(&dir);
    let r = run(
        &e,
        j!({"insert": "users", "docs": [
            {"_id": "u1", "name": "Ada", "age": 36, "tags": ["math", "eng"], "addr": {"city": "London"}},
            {"_id": "u2", "name": "Grace", "age": 45, "tags": ["navy", "eng"], "addr": {"city": "NYC"}},
            {"_id": "u3", "name": "Linus", "age": 28, "tags": ["os"]}
        ]}),
    );
    assert_eq!(r["inserted"], 3);
    let r = run(&e, j!({"find": "users", "filter": {"tags": "eng"}, "sort": {"age": -1}, "project": {"name": 1}}));
    assert_eq!(r["docs"], j!([{"_id": "u2", "name": "Grace"}, {"_id": "u1", "name": "Ada"}]));
    let r = run(&e, j!({"find": "users", "filter": {"age": {"$gte": 30}, "addr.city": {"$regex": "^L"}}}));
    assert_eq!(r["docs"].as_array().unwrap().len(), 1);
    // index + planner
    run(&e, j!({"createIndex": "users", "index": {"paths": ["age"]}}));
    let r = run(&e, j!({"explain": true, "find": "users", "filter": {"age": {"$gt": 30}}}));
    assert!(r["plan"]["plan"].as_str().unwrap().contains("index"), "{r}");
    let r = run(&e, j!({"find": "users", "filter": {"age": {"$gt": 30}}, "sort": {"_id": 1}}));
    assert_eq!(r["docs"].as_array().unwrap().len(), 2);
    // unique index rejects duplicates
    run(&e, j!({"createIndex": "users", "index": {"paths": ["name"], "unique": true}}));
    let err = run_err(&e, j!({"insert": "users", "docs": [{"name": "Ada"}]}));
    assert!(err.contains("duplicate"), "{err}");
    // update operators
    let r =
        run(&e, j!({"update": "users", "filter": {"_id": "u3"}, "patch": {"$inc": {"age": 1}, "$push": {"tags": "linux"}, "$set": {"addr.city": "Helsinki"}}}));
    assert_eq!(r["modified"], 1);
    let r = run(&e, j!({"findOne": "users", "filter": {"_id": "u3"}}));
    assert_eq!(r["doc"]["age"], 29);
    assert_eq!(r["doc"]["addr"]["city"], "Helsinki");
    // upsert
    let r = run(&e, j!({"update": "users", "filter": {"_id": "u4"}, "patch": {"$set": {"name": "Barbara"}}, "upsert": true}));
    assert_eq!(r["upsertedId"], "u4");
    // count + delete
    assert_eq!(run(&e, j!({"count": "users"}))["count"], 4);
    assert_eq!(run(&e, j!({"delete": "users", "filter": {"age": {"$lt": 30}}}))["deleted"], 1);
    assert_eq!(run(&e, j!({"count": "users"}))["count"], 3);
    // shapes
    let r = run(&e, j!({"shapes": "users"}));
    assert_eq!(r["documents"], 3);
    assert!(r["paths"]["addr.city"]["text"].as_i64().unwrap() >= 2, "{r}");
    // validation
    run(&e, j!({"createCollection": "strict", "options": {"validation": {"type": "object", "required": ["n"], "properties": {"n": {"type": "integer"}}}}}));
    let err = run_err(&e, j!({"insert": "strict", "docs": [{"n": "x"}]}));
    assert!(err.contains("validation"), "{err}");
    // persistence across reopen (WAL replay)
    drop(e);
    let e = open(&dir);
    assert_eq!(run(&e, j!({"count": "users"}))["count"], 3);
    let r = run(&e, j!({"find": "users", "filter": {"age": {"$gt": 40}}}));
    assert_eq!(r["docs"][0]["_id"], "u2");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pipelines_lookup_group_and_search() {
    let dir = tmp("pipe");
    let e = open(&dir);
    run(
        &e,
        j!({"insert": "orders", "docs": [
            {"_id": 1, "cust": "c1", "total": 10.0, "items": [{"sku": "a", "q": 1}, {"sku": "b", "q": 2}], "ts": {"$date": "2026-12-20T10:15:00Z"}},
            {"_id": 2, "cust": "c1", "total": 20.0, "items": [{"sku": "a", "q": 3}], "ts": {"$date": "2026-12-20T10:45:00Z"}},
            {"_id": 3, "cust": "c2", "total": 5.0, "items": [], "ts": {"$date": "2026-12-20T11:05:00Z"}}
        ]}),
    );
    run(
        &e,
        j!({"insert": "customers", "docs": [{"_id": "c1", "name": "Acme", "desc": "trail running shoes and gear"}, {"_id": "c2", "name": "Globex", "desc": "cheap office chairs"}]}),
    );
    let r = run(
        &e,
        j!({"aggregate": "orders", "pipeline": [
            {"$match": {"total": {"$gte": 5}}},
            {"$group": {"_id": "$cust", "sum": {"$sum": "$total"}, "n": {"$count": {}}, "skus": {"$push": "$items.sku"}}},
            {"$sort": {"sum": -1}},
            {"$lookup": {"from": "customers", "localField": "_id", "foreignField": "_id", "as": "cust"}},
            {"$unwind": "$cust"},
            {"$project": {"name": "$cust.name", "sum": 1, "n": 1}}
        ]}),
    );
    assert_eq!(r["docs"], j!([{"_id": "c1", "n": 2, "name": "Acme", "sum": 30.0}, {"_id": "c2", "n": 1, "name": "Globex", "sum": 5.0}]));
    // unwind + group by hour bucket
    let r = run(
        &e,
        j!({"aggregate": "orders", "pipeline": [
            {"$window": {"$timeBucket": {"path": "ts", "size": "1h", "output": {"revenue": {"$sum": "$total"}}}}},
            {"$sort": {"bucket": 1}}
        ]}),
    );
    let docs = r["docs"].as_array().unwrap();
    assert_eq!(docs.len(), 2, "{r}");
    assert_eq!(docs[0]["revenue"], 30.0);
    // text search with index and without
    let r = run(&e, j!({"find": "customers", "filter": {"$text": "running shoes"}}));
    assert_eq!(r["docs"][0]["_id"], "c1");
    run(&e, j!({"createIndex": "customers", "index": {"kind": "text", "paths": ["name", "desc"]}}));
    let r = run(&e, j!({"explain": true, "find": "customers", "filter": {"$text": "running shoes"}}));
    assert!(r["plan"]["plan"].as_str().unwrap().contains("text index"), "{r}");
    let r = run(&e, j!({"find": "customers", "filter": {"$text": "shoe -cheap"}}));
    assert_eq!(r["docs"].as_array().unwrap().len(), 1);
    assert_eq!(r["docs"][0]["_id"], "c1");
    // facet + count
    let r = run(
        &e,
        j!({"aggregate": "orders", "pipeline": [{"$facet": {"big": [{"$match": {"total": {"$gte": 10}}}, {"$count": "n"}], "all": [{"$count": "n"}]}}]}),
    );
    assert_eq!(r["docs"][0]["big"][0]["n"], 2);
    assert_eq!(r["docs"][0]["all"][0]["n"], 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vectors_graph_and_geo() {
    let dir = tmp("vec");
    let e = open(&dir);
    let mut docs = Vec::new();
    for i in 0..200 {
        let a = i as f64 / 200.0 * std::f64::consts::TAU;
        docs.push(j!({"_id": i, "emb": {"$vector": [a.cos(), a.sin(), 0.5]}, "cat": if i % 2 == 0 {"even"} else {"odd"}}));
    }
    run(&e, j!({"insert": "items", "docs": docs}));
    let q = j!({"$vector": [1.0, 0.0, 0.5]});
    // brute force
    let r = run(&e, j!({"aggregate": "items", "pipeline": [{"$knn": {"path": "emb", "query": q.clone(), "k": 3}}]}));
    assert_eq!(r["docs"][0]["_id"], 0);
    // with HNSW index
    run(&e, j!({"createIndex": "items", "index": {"kind": "vector", "path": "emb", "metric": "cosine"}}));
    let r = run(&e, j!({"aggregate": "items", "pipeline": [{"$knn": {"path": "emb", "query": q.clone(), "k": 3, "filter": {"cat": "odd"}}}]}));
    let ids: Vec<i64> = r["docs"].as_array().unwrap().iter().map(|d| d["_id"].as_i64().unwrap()).collect();
    assert_eq!(ids.len(), 3);
    assert!(ids.iter().all(|i| i % 2 == 1), "{ids:?}");
    assert!(ids.contains(&1) || ids.contains(&199), "{ids:?}");
    // graph: implicit edges via $ref
    run(
        &e,
        j!({"insert": "people", "docs": [
            {"_id": "a", "name": "A", "friends": [{"$ref": {"coll": "people", "id": "b"}}]},
            {"_id": "b", "name": "B", "friends": [{"$ref": {"coll": "people", "id": "c"}}]},
            {"_id": "c", "name": "C", "friends": []}
        ]}),
    );
    let r = run(
        &e,
        j!({"aggregate": "people", "pipeline": [
            {"$match": {"_id": "a"}},
            {"$traverse": {"via": "friends", "direction": "out", "depth": [1, 2], "as": "network"}},
            {"$project": {"ids": "$network._id"}}
        ]}),
    );
    assert_eq!(r["docs"][0]["ids"], j!(["b", "c"]));
    let r = run(
        &e,
        j!({"aggregate": "people", "pipeline": [
            {"$match": {"_id": "c"}},
            {"$traverse": {"via": "friends", "direction": "in", "depth": [1, 1], "as": "followers"}},
            {"$project": {"ids": "$followers._id"}}
        ]}),
    );
    assert_eq!(r["docs"][0]["ids"], j!(["b"]));
    // geo
    run(
        &e,
        j!({"insert": "places", "docs": [
            {"_id": "blr", "loc": {"$geo": {"type": "Point", "coordinates": [77.59, 12.97]}}},
            {"_id": "del", "loc": {"$geo": {"type": "Point", "coordinates": [77.21, 28.61]}}}
        ]}),
    );
    let r = run(&e, j!({"find": "places", "filter": {"loc": {"$near": {"point": [77.6, 12.98], "maxDistance": 20000}}}}));
    assert_eq!(r["docs"].as_array().unwrap().len(), 1);
    assert_eq!(r["docs"][0]["_id"], "blr");
    // the same queries through a geo (geohash cell) index
    run(
        &e,
        j!({"insert": "places", "docs": [
            {"_id": "mum", "loc": {"$geo": {"type": "Point", "coordinates": [72.87, 19.07]}}},
            {"_id": "zone", "loc": {"$geo": {"type": "Polygon", "coordinates": [[[77.0, 12.0], [78.0, 12.0], [78.0, 13.5], [77.0, 13.5], [77.0, 12.0]]]}}}
        ]}),
    );
    run(&e, j!({"createIndex": "places", "index": {"kind": "geo", "path": "loc"}}));
    let r = run(&e, j!({"explain": true, "find": "places", "filter": {"loc": {"$near": {"point": [77.6, 12.98], "maxDistance": 20000}}}}));
    assert!(r["plan"]["plan"].as_str().unwrap().contains("geo index"), "{r}");
    // polygons are matched by centroid distance (the zone centroid is ~48 km away)
    let r = run(&e, j!({"find": "places", "filter": {"loc": {"$near": {"point": [77.6, 12.98], "maxDistance": 60000}}}}));
    let ids: Vec<&str> = r["docs"].as_array().unwrap().iter().map(|d| d["_id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"blr") && ids.contains(&"zone") && !ids.contains(&"del"), "{ids:?}");
    // unbounded $near returns nearest first
    let r = run(&e, j!({"find": "places", "filter": {"loc": {"$near": {"point": [72.9, 19.0]}}}, "limit": 1}));
    assert_eq!(r["docs"][0]["_id"], "mum", "{r}");
    // $geoWithin with a box through the index
    let r = run(&e, j!({"find": "places", "filter": {"loc": {"$geoWithin": {"$box": [[77.0, 28.0], [78.0, 29.0]]}}}}));
    assert_eq!(r["docs"].as_array().unwrap().len(), 1);
    assert_eq!(r["docs"][0]["_id"], "del");
    let r = run(&e, j!({"explain": true, "find": "places", "filter": {"loc": {"$geoWithin": {"$box": [[77.0, 28.0], [78.0, 29.0]]}}}}));
    assert!(r["plan"]["plan"].as_str().unwrap().contains("geo index"), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn time_travel_history_changes_and_live() {
    let dir = tmp("time");
    let e = open(&dir);
    run(&e, j!({"insert": "acct", "docs": [{"_id": "x", "bal": 100}]}));
    std::thread::sleep(std::time::Duration::from_millis(5));
    let t1 = mmdb_types::time::format_rfc3339(mmdb_types::time::now_nanos());
    std::thread::sleep(std::time::Duration::from_millis(5));
    run(&e, j!({"update": "acct", "filter": {"_id": "x"}, "patch": {"$inc": {"bal": -30}}}));
    run(&e, j!({"update": "acct", "filter": {"_id": "x"}, "patch": {"$inc": {"bal": -20}}}));
    let r = run(&e, j!({"findOne": "acct", "filter": {"_id": "x"}}));
    assert_eq!(r["doc"]["bal"], 50);
    let r = run(&e, j!({"findOne": "acct", "filter": {"_id": "x"}, "asOf": t1}));
    assert_eq!(r["doc"]["bal"], 100, "{r}");
    let r = run(&e, j!({"history": "acct", "id": "x"}));
    assert_eq!(r["versions"].as_array().unwrap().len(), 3);
    assert_eq!(r["versions"][0]["doc"]["bal"], 50);
    let r = run(&e, j!({"diff": "acct", "id": "x", "from": t1, "to": "now"}));
    assert_eq!(r["changes"][0]["path"], "bal");
    // change stream
    let r = run(&e, j!({"changes": true, "since": 0, "collection": "acct"}));
    let ch = r["changes"].as_array().unwrap();
    assert_eq!(ch.len(), 3, "{r}");
    assert_eq!(ch[0]["op"], "insert");
    assert_eq!(ch[2]["doc"]["bal"], 50);
    // live pipeline
    let r = run(&e, j!({"live": "create", "name": "rich", "request": {"find": "acct", "filter": {"bal": {"$gte": 50}}}}));
    assert_eq!(r["docs"].as_array().unwrap().len(), 1);
    run(&e, j!({"update": "acct", "filter": {"_id": "x"}, "patch": {"$inc": {"bal": -10}}}));
    let r = run(&e, j!({"live": "poll", "name": "rich"}));
    assert_eq!(r["deltas"][0]["kind"], "remove", "{r}");
    run(&e, j!({"insert": "acct", "docs": [{"_id": "y", "bal": 900}]}));
    let r = run(&e, j!({"live": "poll", "name": "rich"}));
    assert_eq!(r["deltas"][0]["kind"], "add");
    assert_eq!(r["deltas"][0]["doc"]["_id"], "y");
    // transactions: conflict detection
    let mut a = e.begin();
    let mut b = e.begin();
    let coll = e.resolve_collection("acct").unwrap();
    e.update_docs(
        &mut a,
        &coll,
        &json::parse_document(r#"{"_id":"y"}"#).unwrap(),
        &json::parse_document(r#"{"$inc":{"bal":1}}"#).unwrap(),
        &Default::default(),
    )
    .unwrap();
    e.update_docs(
        &mut b,
        &coll,
        &json::parse_document(r#"{"_id":"y"}"#).unwrap(),
        &json::parse_document(r#"{"$inc":{"bal":1}}"#).unwrap(),
        &Default::default(),
    )
    .unwrap();
    e.commit(a).unwrap();
    assert!(matches!(e.commit(b), Err(mmdb_core::EngineError::Conflict(_))));
    // multi-op transaction request
    let r = run(
        &e,
        j!({"transaction": [
            {"update": "acct", "filter": {"_id": "y"}, "patch": {"$inc": {"bal": -100}}},
            {"update": "acct", "filter": {"_id": "x"}, "patch": {"$inc": {"bal": 100}}}
        ]}),
    );
    assert_eq!(r["results"].as_array().unwrap().len(), 2);
    assert_eq!(run(&e, j!({"findOne": "acct", "filter": {"_id": "x"}}))["doc"]["bal"], 140);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn kv_ttl_blobs_and_maintenance() {
    let dir = tmp("kv");
    let e = open(&dir);
    run(&e, j!({"put": "cache", "key": "s:1", "value": {"uid": 7}}));
    run(&e, j!({"put": "cache", "key": "s:2", "value": "plain", "ttl": "1ms"}));
    assert_eq!(run(&e, j!({"get": "cache", "key": "s:1"}))["value"]["uid"], 7);
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(run(&e, j!({"get": "cache", "key": "s:2"}))["value"], J::Null);
    let r = run(&e, j!({"scan": "cache", "from": "s:", "to": "s;", "limit": 10}));
    assert!(!r["items"].as_array().unwrap().is_empty());
    run(&e, j!({"maintenance": true}));
    assert_eq!(run(&e, j!({"del": "cache", "key": "s:1"}))["deleted"], 1);
    // blobs referenced from documents
    let b = e.put_blob(b"hello blob").unwrap();
    let bj = json::to_json(&b);
    run(&e, j!({"insert": "files", "docs": [{"_id": "f1", "data": bj}]}));
    let Value::Blob { hash, .. } = b else { panic!() };
    assert_eq!(e.get_blob(&hash).unwrap(), b"hello blob");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mergeable_collections_sync_and_converge() {
    let d1 = tmp("sync1");
    let d2 = tmp("sync2");
    let a = open(&d1);
    let b = open(&d2);
    run(&a, j!({"createCollection": "notes", "options": {"mergeable": true}}));
    run(&b, j!({"createCollection": "notes", "options": {"mergeable": true}}));
    run(&a, j!({"insert": "notes", "docs": [{"_id": "n1", "title": "hello", "likes": 0, "tags": []}]}));
    // sync a -> b
    let rep = mmdb_core::sync::sync_with(&a, &mmdb_core::sync::LocalPeer(&b), None, 100).unwrap();
    assert_eq!(rep.pushed, 1);
    assert_eq!(run(&b, j!({"findOne": "notes", "filter": {"_id": "n1"}}))["doc"]["title"], "hello");
    // concurrent offline edits on both sides
    run(&a, j!({"update": "notes", "filter": {"_id": "n1"}, "patch": {"$inc": {"likes": 2}, "$addToSet": {"tags": "a"}, "$set": {"title": "from a"}}}));
    std::thread::sleep(std::time::Duration::from_millis(2));
    run(&b, j!({"update": "notes", "filter": {"_id": "n1"}, "patch": {"$inc": {"likes": 3}, "$addToSet": {"tags": "b"}, "$set": {"title": "from b"}}}));
    run(&b, j!({"insert": "notes", "docs": [{"_id": "n2", "title": "only b"}]}));
    // sync both ways, twice (second round is a no-op)
    mmdb_core::sync::sync_with(&a, &mmdb_core::sync::LocalPeer(&b), None, 100).unwrap();
    let rep = mmdb_core::sync::sync_with(&a, &mmdb_core::sync::LocalPeer(&b), None, 100).unwrap();
    assert_eq!(rep.pushed + rep.pulled, 0, "{rep:?}");
    let da = run(&a, j!({"find": "notes", "sort": {"_id": 1}}))["docs"].clone();
    let db = run(&b, j!({"find": "notes", "sort": {"_id": 1}}))["docs"].clone();
    assert_eq!(da, db, "replicas diverged:\n{da}\n{db}");
    assert_eq!(da[0]["likes"], 5);
    assert_eq!(da[0]["title"], "from b"); // later HLC wins
    let mut tags: Vec<String> = da[0]["tags"].as_array().unwrap().iter().map(|t| t.as_str().unwrap().to_string()).collect();
    tags.sort();
    assert_eq!(tags, vec!["a", "b"]);
    assert_eq!(da.as_array().unwrap().len(), 2);
    // delete on one side propagates
    run(&b, j!({"delete": "notes", "filter": {"_id": "n2"}}));
    mmdb_core::sync::sync_with(&a, &mmdb_core::sync::LocalPeer(&b), None, 100).unwrap();
    assert_eq!(run(&a, j!({"count": "notes"}))["count"], 1);
    // mergeable writes never conflict
    let coll = a.resolve_collection("notes").unwrap();
    let mut t1 = a.begin();
    let mut t2 = a.begin();
    a.update_docs(
        &mut t1,
        &coll,
        &json::parse_document(r#"{"_id":"n1"}"#).unwrap(),
        &json::parse_document(r#"{"$inc":{"likes":1}}"#).unwrap(),
        &Default::default(),
    )
    .unwrap();
    a.update_docs(
        &mut t2,
        &coll,
        &json::parse_document(r#"{"_id":"n1"}"#).unwrap(),
        &json::parse_document(r#"{"$inc":{"likes":1}}"#).unwrap(),
        &Default::default(),
    )
    .unwrap();
    a.commit(t1).unwrap();
    a.commit(t2).unwrap();
    assert_eq!(run(&a, j!({"findOne": "notes", "filter": {"_id": "n1"}}))["doc"]["likes"], 7);
    // wire format round trip
    let ops = a.ops_since(&Default::default(), None, None, 1000).unwrap();
    let v = mmdb_core::sync::ops_to_value(&ops);
    let back = mmdb_core::sync::ops_from_value(&json::from_json(&json::to_json(&v)).unwrap()).unwrap();
    assert_eq!(back.len(), ops.len());
    let _ = std::fs::remove_dir_all(&d1);
    let _ = std::fs::remove_dir_all(&d2);
}

#[test]
fn bulk_writes_flush_compact_and_recover() {
    let dir = tmp("bulk");
    let e = open(&dir);
    let mut docs = Vec::new();
    for i in 0..5000 {
        docs.push(j!({"_id": i, "g": i % 10, "payload": "x".repeat(200)}));
    }
    run(&e, j!({"insert": "big", "docs": docs}));
    run(&e, j!({"createIndex": "big", "index": {"paths": ["g"]}}));
    for i in 0..500 {
        run(&e, j!({"update": "big", "filter": {"_id": i}, "patch": {"$set": {"g": 99}}}));
    }
    e.flush().unwrap();
    let r = run(&e, j!({"count": "big", "filter": {"g": 99}}));
    assert_eq!(r["count"], 500);
    let st = run(&e, j!({"stats": true}));
    assert!(st["flushes"].as_i64().unwrap() >= 1, "{st}");
    drop(e);
    let e = open(&dir);
    assert_eq!(run(&e, j!({"count": "big", "filter": {"g": 99}}))["count"], 500);
    assert_eq!(run(&e, j!({"count": "big"}))["count"], 5000);
    let v = run(&e, j!({"verify": true}));
    assert!(v["report"].as_array().map(|a| a.iter().all(|l| l.as_str().unwrap().contains("ok"))).unwrap_or(true), "{v}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wasm_functions_stage_and_triggers() {
    let dir = tmp("wasm");
    let e = open(&dir);
    let module = mmdb_core::wasm::echo_module();
    let wasm_b64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&module)
    };
    let r = run(&e, j!({"createFunction": "echo", "wasm": {"$bytes": wasm_b64}}));
    assert_eq!(r["function"]["name"], "echo");
    assert_eq!(run(&e, j!({"listFunctions": true}))["functions"].as_array().unwrap().len(), 1);
    let r = run(&e, j!({"callFunction": "echo", "input": {"x": [1, 2, 3]}}));
    assert_eq!(r["output"], j!({"x": [1, 2, 3]}));
    run(&e, j!({"insert": "items", "docs": [{"_id": 1, "v": 10}, {"_id": 2, "v": 20}]}));
    // $fn with `as`: the output lands in a field
    let r = run(
        &e,
        j!({"aggregate": "items", "pipeline": [{"$fn": {"name": "echo", "input": {"doubled": {"$multiply": ["$v", 2]}}, "as": "out"}}, {"$sort": {"_id": 1}}]}),
    );
    assert_eq!(r["docs"][1]["out"]["doubled"], 40);
    // $fn without `as`: output replaces the document
    let r = run(&e, j!({"aggregate": "items", "pipeline": [{"$fn": "echo"}, {"$sort": {"_id": 1}}]}));
    assert_eq!(r["docs"][0]["v"], 10);
    // a bad module is rejected
    let err = run_err(&e, j!({"createFunction": "bad", "wasm": {"$bytes": "AAAA"}}));
    assert!(err.contains("invalid wasm"), "{err}");
    // triggers: echo returns the change document itself, which has no "requests", so it is a no-op; it must still fire
    run(&e, j!({"createTrigger": "audit", "collection": "items", "function": "echo", "on": ["insert"]}));
    run(&e, j!({"insert": "items", "docs": [{"_id": 3, "v": 30}]}));
    let r = run(&e, j!({"runTriggers": true, "since": 0}));
    assert_eq!(r["fired"], 3, "{r}");
    run(&e, j!({"dropTrigger": "audit"}));
    run(&e, j!({"dropFunction": "echo"}));
    assert!(run_err(&e, j!({"callFunction": "echo", "input": 1})).contains("not found"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn projection_pushdown_decodes_partially_and_stays_correct() {
    let dir = tmp("proj");
    let e = open(&dir);
    let mut docs = Vec::new();
    for i in 0..300 {
        docs.push(j!({"_id": i, "g": i % 7, "name": format!("n{i}"), "a": 1, "b": 2, "c": 3, "d": 4, "e": 5, "f": 6, "nested": {"x": i, "y": [1,2,3]}, "blob": "z".repeat(500)}));
    }
    run(&e, j!({"insert": "wide", "docs": docs}));
    let r = run(&e, j!({"find": "wide", "filter": {"g": 3}, "project": {"name": 1, "nested.x": 1}, "sort": {"name": -1}, "limit": 3}));
    let got = r["docs"].as_array().unwrap();
    assert_eq!(got.len(), 3);
    assert_eq!(got[0], j!({"_id": 94, "name": "n94", "nested": {"x": 94}}), "{r}");
    assert_eq!(run(&e, j!({"count": "wide", "filter": {"g": {"$in": [1, 2]}}}))["count"], 86);
    // excluded _id and nested filters still work
    let r = run(&e, j!({"find": "wide", "filter": {"nested.x": 5}, "project": {"_id": 0, "g": 1}}));
    assert_eq!(r["docs"], j!([{"g": 5}]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn timeseries_collections() {
    let dir = tmp("tseries");
    let e = open(&dir);
    run(&e, j!({"createCollection": "metrics", "options": {"timeseries": {"timeField": "ts", "metaField": "tags", "granularity": "minutes"}}}));
    // 5000 points, 2 series, 50 hours (one point every 72 s per series)
    let base = mmdb_types::time::parse_rfc3339("2026-12-20T00:00:00Z").unwrap();
    let mut docs = Vec::new();
    for i in 0..5000i64 {
        let series = if i % 2 == 0 { "cpu" } else { "mem" };
        let ts = base + (i / 2) * 72 * 1_000_000_000;
        let value = (i / 2) as f64; // monotonically increasing per series
        docs.push(j!({"ts": {"$date": mmdb_types::time::format_rfc3339(ts)}, "tags": {"host": "h1", "kind": series}, "value": value}));
    }
    let r = run(&e, j!({"insert": "metrics", "docs": docs}));
    assert_eq!(r["inserted"], 5000);
    // ids are [timestamp, uuid]
    assert!(r["ids"][0].as_array().map(|a| a.len() == 2 && a[0].get("$date").is_some()).unwrap_or(false), "{}", r["ids"][0]);
    // a document without the time field is rejected
    let err = run_err(&e, j!({"insert": "metrics", "docs": [{"value": 1}]}));
    assert!(err.contains("time field"), "{err}");
    // time-window query uses the _id range
    let lo = mmdb_types::time::format_rfc3339(base + 10 * 3_600_000_000_000);
    let hi = mmdb_types::time::format_rfc3339(base + 12 * 3_600_000_000_000);
    let r = run(&e, j!({"explain": true, "find": "metrics", "filter": {"ts": {"$gte": {"$date": lo}, "$lt": {"$date": hi}}}}));
    assert!(r["plan"]["plan"].as_str().unwrap().contains("_id range"), "{r}");
    let r = run(&e, j!({"count": "metrics", "filter": {"ts": {"$gte": {"$date": lo}, "$lt": {"$date": hi}}}}));
    assert_eq!(r["count"], 200, "{r}"); // 2 h = 100 points per series
                                        // hourly buckets with $rate and fill over a gappy subset
    let r = run(
        &e,
        j!({"aggregate": "metrics", "pipeline": [
            {"$match": {"tags.kind": "cpu", "ts": {"$lt": {"$date": hi}}}},
            {"$window": {"$timeBucket": {"path": "ts", "size": "1h", "output": {"avg": {"$avg": "$value"}, "rate": {"$rate": "$value"}, "n": {"$count": {}}}}}}
        ]}),
    );
    let b = r["docs"].as_array().unwrap();
    assert_eq!(b.len(), 12, "{r}");
    assert_eq!(b[0]["n"], 50);
    let rate = b[0]["rate"].as_f64().unwrap();
    assert!((rate - 49.0 / 3600.0).abs() < 1e-9, "rate {rate}");
    // fill: drop hours 3..5 with a $match, then fill linearly
    let r = run(
        &e,
        j!({"aggregate": "metrics", "pipeline": [
            {"$match": {"tags.kind": "cpu", "ts": {"$lt": {"$date": hi}}, "$or": [{"value": {"$lt": 150}}, {"value": {"$gte": 300}}]}},
            {"$window": {"$timeBucket": {"path": "ts", "size": "1h", "fill": "linear", "output": {"avg": {"$avg": "$value"}}}}}
        ]}),
    );
    let b = r["docs"].as_array().unwrap();
    assert_eq!(b.len(), 12, "{r}");
    assert_eq!(b[3]["filled"], true);
    assert_eq!(b[4]["filled"], true);
    assert!(b[3]["avg"].as_f64().unwrap() > b[2]["avg"].as_f64().unwrap());
    assert!(b[5]["avg"].as_f64().unwrap() > b[4]["avg"].as_f64().unwrap());
    // $downsample per series
    let r = run(
        &e,
        j!({"aggregate": "metrics", "pipeline": [
            {"$downsample": {"path": "ts", "size": "10h", "of": "$value", "keep": ["min", "max", "count"], "partitionBy": "$tags.kind"}}
        ]}),
    );
    let b = r["docs"].as_array().unwrap();
    assert_eq!(b.len(), 12, "{r}"); // buckets are epoch-aligned: 6 per series x 2 series
    assert_eq!(b[0]["count"], 100); // first bucket holds 2 h (midnight is 8 h into a 10 h bucket)
    assert_eq!(b[0]["min"], 0.0);
    assert_eq!(b[1]["count"], 500);
    // stats
    let r = run(&e, j!({"timeseries": "stats", "collection": "metrics"}));
    assert_eq!(r["documents"], 5000);
    assert_eq!(r["series"], 2);
    assert!(r["buckets"].as_i64().unwrap() > 2000, "{r}");
    // retention
    run(&e, j!({"createCollection": "short", "options": {"timeseries": {"timeField": "t", "retention": "1ms"}}}));
    run(&e, j!({"insert": "short", "docs": [{"t": {"$date": "2026-12-01T00:00:00Z"}, "v": 1}, {"t": {"$date": "2026-12-02T00:00:00Z"}, "v": 2}]}));
    let r = run(&e, j!({"maintenance": true}));
    assert_eq!(r["retentionDeleted"], 2, "{r}");
    assert_eq!(run(&e, j!({"count": "short"}))["count"], 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn databases() {
    let dir = tmp("dbs");
    let e = open(&dir);
    run(&e, j!({"createDatabase": "shop"}));
    // a db-scoped insert lands in shop.orders; the same op without db lands in default.orders
    run(&e, j!({"db": "shop", "insert": "orders", "docs": [{"_id": 1, "cust": "c1", "total": 10}, {"_id": 2, "cust": "c2", "total": 5}]}));
    run(&e, j!({"insert": "orders", "docs": [{"_id": 9, "cust": "x", "total": 1}]}));
    run(&e, j!({"db": "shop", "insert": "customers", "docs": [{"_id": "c1", "name": "Acme"}, {"_id": "c2", "name": "Globex"}]}));
    assert_eq!(run(&e, j!({"db": "shop", "count": "orders"}))["count"], 2);
    assert_eq!(run(&e, j!({"count": "orders"}))["count"], 1);
    assert_eq!(run(&e, j!({"count": "shop.orders"}))["count"], 2, "qualified names work without db");
    // listDatabases with counts; _system hidden unless asked
    let r = run(&e, j!({"listDatabases": true}));
    let dbs = r["databases"].as_array().unwrap();
    let shop = dbs.iter().find(|d| d["name"] == "shop").expect("shop listed");
    assert_eq!(shop["collections"], 2);
    assert_eq!(shop["documents"], 4);
    assert!(dbs.iter().any(|d| d["name"] == "default"));
    assert!(!dbs.iter().any(|d| d["name"] == "_system"));
    run(&e, j!({"insert": "_system.notes", "docs": [{"a": 1}]}));
    let r = run(&e, j!({"listDatabases": true, "includeSystem": true}));
    assert!(r["databases"].as_array().unwrap().iter().any(|d| d["name"] == "_system"));
    // listCollections scoping and output fields
    let r = run(&e, j!({"listCollections": true, "db": "shop"}));
    let cols = r["collections"].as_array().unwrap();
    assert_eq!(cols.len(), 2, "{r}");
    assert!(cols.iter().all(|c| c["database"] == "shop"));
    assert!(cols.iter().any(|c| c["collection"] == "orders" && c["name"] == "shop.orders"));
    let r = run(&e, j!({"listCollections": true}));
    assert!(r["collections"].as_array().unwrap().iter().all(|c| c["database"] == "default"));
    let r = run(&e, j!({"listCollections": true, "all": true}));
    assert!(r["collections"].as_array().unwrap().len() >= 3);
    assert!(!r["collections"].as_array().unwrap().iter().any(|c| c["database"] == "_system"));
    // $lookup inside a db-scoped pipeline is qualified too
    let r = run(
        &e,
        j!({"db": "shop", "aggregate": "orders", "pipeline": [
            {"$lookup": {"from": "customers", "localField": "cust", "foreignField": "_id", "as": "c"}},
            {"$unwind": "$c"}, {"$project": {"name": "$c.name"}}, {"$sort": {"_id": 1}}
        ]}),
    );
    assert_eq!(r["docs"][0]["name"], "Acme");
    // transactions inherit the database
    run(&e, j!({"db": "shop", "transaction": [{"update": "orders", "filter": {"_id": 1}, "patch": {"$inc": {"total": 1}}}]}));
    assert_eq!(run(&e, j!({"findOne": "shop.orders", "filter": {"_id": 1}}))["doc"]["total"], 11);
    // invalid names
    assert!(run_err(&e, j!({"createDatabase": "bad name"})).contains("invalid database name"));
    assert!(run_err(&e, j!({"insert": "a.b.c", "docs": [{}]})).contains("invalid"));
    assert!(run_err(&e, j!({"db": "shop", "insert": "sp ace", "docs": [{}]})).contains("invalid collection name"));
    // an empty database created explicitly is listed
    run(&e, j!({"createDatabase": "empty"}));
    let r = run(&e, j!({"listDatabases": true}));
    let empty = r["databases"].as_array().unwrap().iter().find(|d| d["name"] == "empty").unwrap();
    assert_eq!(empty["collections"], 0);
    // dropDatabase drops only shop
    let r = run(&e, j!({"dropDatabase": "shop"}));
    assert_eq!(r["dropped"], 2);
    assert_eq!(run(&e, j!({"count": "orders"}))["count"], 1);
    assert_eq!(run(&e, j!({"find": "shop.orders"}))["docs"], j!([]), "a dropped collection reads as empty");
    assert_eq!(run(&e, j!({"listCollections": true, "db": "shop"}))["collections"].as_array().unwrap().len(), 0);
    assert!(!run(&e, j!({"listDatabases": true}))["databases"].as_array().unwrap().iter().any(|d| d["name"] == "shop"));
    assert!(run_err(&e, j!({"dropDatabase": "_system"})).contains("cannot be dropped"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dropping_a_mergeable_collection_forgets_its_op_log() {
    let d1 = tmp("dropsync1");
    let d2 = tmp("dropsync2");
    let a = open(&d1);
    let b = open(&d2);
    run(&a, j!({"createCollection": "notes", "options": {"mergeable": true}}));
    for i in 0..5 {
        run(&a, j!({"insert": "notes", "docs": [{"_id": i, "n": i}]}));
    }
    assert!(a.ops_since(&Default::default(), None, None, 100).unwrap().len() >= 5);
    run(&a, j!({"dropCollection": "notes"}));
    assert_eq!(a.ops_since(&Default::default(), None, None, 100).unwrap().len(), 0, "op log must be cleared with the collection");
    // recreate under the same name: a fresh replica sees only the new ops
    run(&a, j!({"createCollection": "notes", "options": {"mergeable": true}}));
    run(&a, j!({"insert": "notes", "docs": [{"_id": 100, "n": 100}]}));
    run(&b, j!({"createCollection": "notes", "options": {"mergeable": true}}));
    mmdb_core::sync::sync_with(&a, &mmdb_core::sync::LocalPeer(&b), None, 100).unwrap();
    assert_eq!(run(&b, j!({"count": "notes"}))["count"], 1);
    assert_eq!(run(&a, j!({"count": "notes"}))["count"], 1);
    drop(a);
    drop(b);
    let _ = std::fs::remove_dir_all(&d1);
    let _ = std::fs::remove_dir_all(&d2);
}
