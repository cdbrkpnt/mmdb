//! Three shards behind one router.

use std::sync::Arc;

use mmdb_core::{Engine, EngineOptions};
use mmdb_kernel::StoreOptions;
use serde_json::{json as j, Value as J};

fn tmp(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("mmdb-router-test-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    p
}

async fn start_shard(dir: &std::path::Path) -> String {
    let engine = Arc::new(
        Engine::open(dir, EngineOptions { store: StoreOptions { durability: mmdb_kernel::Durability::None, ..Default::default() }, ..Default::default() })
            .unwrap(),
    );
    let app = mmdb_server::router(engine, mmdb_server::ServerOptions::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn post(url: &str, body: J) -> (u16, J) {
    match ureq::post(&format!("{url}/v1/db")).send_json(&body) {
        Ok(r) => (200, r.into_json().unwrap()),
        Err(ureq::Error::Status(c, r)) => (c, r.into_json().unwrap_or(J::Null)),
        Err(e) => panic!("{e}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn routes_scatters_and_merges() {
    let dirs: Vec<_> = (0..3).map(|i| tmp(&format!("s{i}"))).collect();
    let mut shards = Vec::new();
    for d in &dirs {
        shards.push(start_shard(d).await);
    }
    let state = Arc::new(mmdb_router::RouterState::new(shards.clone(), None).unwrap());
    let app = mmdb_router::router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let router_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let shards2 = shards.clone();
    let ru = router_url.clone();
    tokio::task::spawn_blocking(move || {
        let (code, r) = post(&ru, j!({"ping": true}));
        assert_eq!(code, 200);
        assert_eq!(r["shards"], 3);
        // 300 documents, ids assigned by the router or given
        let docs: Vec<J> = (0..300).map(|i| if i % 2 == 0 { j!({"_id": i, "g": i % 5, "v": i}) } else { j!({"g": i % 5, "v": i}) }).collect();
        let (code, r) = post(&ru, j!({"insert": "items", "docs": docs}));
        assert_eq!(code, 200, "{r}");
        assert_eq!(r["inserted"], 300);
        assert_eq!(r["ids"].as_array().unwrap().len(), 300);
        assert_eq!(r["ids"][0], 0);
        // spread across shards
        let mut total = 0;
        for s in &shards2 {
            let (_, c) = post(s, j!({"count": "items"}));
            let n = c["count"].as_i64().unwrap();
            assert!(n > 0, "a shard holds nothing");
            total += n;
        }
        assert_eq!(total, 300);
        // merged find with sort/skip/limit
        let (_, r) = post(&ru, j!({"find": "items", "filter": {"g": 2}, "sort": {"v": -1}, "skip": 2, "limit": 3}));
        let vs: Vec<i64> = r["docs"].as_array().unwrap().iter().map(|d| d["v"].as_i64().unwrap()).collect();
        assert_eq!(vs, vec![287, 282, 277]);
        // count scatters
        let (_, r) = post(&ru, j!({"count": "items", "filter": {"g": {"$in": [0, 1]}}}));
        assert_eq!(r["count"], 120);
        // _id lookup goes to one shard and finds the doc
        let (_, r) = post(&ru, j!({"findOne": "items", "filter": {"_id": 42}}));
        assert_eq!(r["doc"]["v"], 42);
        let owner = mmdb_router::shard_for(&mmdb_types::Value::Int(42), 3);
        let (_, direct) = post(&shards2[owner], j!({"findOne": "items", "filter": {"_id": 42}}));
        assert_eq!(direct["doc"]["v"], 42);
        for (i, s) in shards2.iter().enumerate() {
            if i != owner {
                let (_, other) = post(s, j!({"findOne": "items", "filter": {"_id": 42}}));
                assert!(other["doc"].is_null(), "doc 42 leaked to shard {i}");
            }
        }
        // aggregate: shards do $match, router does $group/$sort
        let (code, r) = post(&ru, j!({"aggregate": "items", "pipeline": [{"$match": {"v": {"$gte": 100}}}, {"$group": {"_id": "$g", "sum": {"$sum": "$v"}, "n": {"$count": {}}}}, {"$sort": {"_id": 1}}]}));
        assert_eq!(code, 200, "{r}");
        let groups = r["docs"].as_array().unwrap();
        assert_eq!(groups.len(), 5);
        let expected: i64 = (100..300).filter(|v| v % 5 == 0).sum();
        assert_eq!(groups[0]["sum"], expected);
        assert_eq!(groups[0]["n"], 40);
        // update and delete by filter
        let (_, r) = post(&ru, j!({"update": "items", "filter": {"g": 4}, "patch": {"$set": {"flag": true}}}));
        assert_eq!(r["modified"], 60);
        let (_, r) = post(&ru, j!({"count": "items", "filter": {"flag": true}}));
        assert_eq!(r["count"], 60);
        let (_, r) = post(&ru, j!({"delete": "items", "filter": {"g": 4}}));
        assert_eq!(r["deleted"], 60);
        let (_, r) = post(&ru, j!({"count": "items"}));
        assert_eq!(r["count"], 240);
        // DDL fans out: an index exists on every shard
        let (code, _) = post(&ru, j!({"createIndex": "items", "index": {"paths": ["g"]}}));
        assert_eq!(code, 200);
        for s in &shards2 {
            let (_, ix) = post(s, j!({"listIndexes": "items"}));
            assert_eq!(ix["indexes"].as_array().unwrap().len(), 1, "{ix}");
        }
        // unsupported things say so
        let (code, r) = post(&ru, j!({"changes": true, "since": 0}));
        assert_eq!(code, 501, "{r}");
        let (code, _) = post(&ru, j!({"update": "items", "filter": {"g": 1}, "patch": {"$set": {"x": 1}}, "upsert": true}));
        assert_eq!(code, 501);
        // single-shard transaction is forwarded
        let (code, r) = post(&ru, j!({"transaction": [{"update": "items", "filter": {"_id": 42}, "patch": {"$inc": {"v": 1}}}, {"findOne": "items", "filter": {"_id": 42}}]}));
        assert_eq!(code, 200, "{r}");
        assert_eq!(r["results"][1]["doc"]["v"], 43);
        // REST by id goes to the owner
        let body: J = ureq::get(&format!("{ru}/v1/collections/items/docs/42")).call().unwrap().into_json().unwrap();
        assert_eq!(body["doc"]["v"], 43, "{body}");
        let top: J = ureq::get(&format!("{ru}/v1/router/topology")).call().unwrap().into_json().unwrap();
        assert_eq!(top["shards"].as_array().unwrap().len(), 3);
    })
    .await
    .unwrap();
    for d in dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}
