//! Ad-hoc timings (run with `cargo test -p mmdb-core --release --test perf -- --ignored --nocapture`).
use mmdb_core::request::execute;
use mmdb_core::{Engine, EngineOptions};
use mmdb_kernel::{Durability, StoreOptions};
use mmdb_types::json;
use serde_json::json as j;
use std::time::Instant;

fn run(e: &Engine, req: serde_json::Value) -> serde_json::Value {
    json::to_json(&execute(e, &json::from_json(&req).unwrap()).unwrap())
}

#[test]
#[ignore]
fn timings() {
    let dir = std::env::temp_dir().join(format!("mmdb-perf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let e = Engine::open(&dir, EngineOptions { store: StoreOptions { durability: Durability::OsBuffer, ..Default::default() }, ..Default::default() }).unwrap();
    let mut docs = Vec::new();
    for i in 0..100_000u64 {
        docs.push(j!({"_id": i, "user": format!("u{}", i % 1000), "score": (i * 7919) % 10_000, "tags": ["a", "b"], "ts": {"$date": "2026-12-22T10:00:00Z"}}));
        if docs.len() == 1000 {
            run(&e, j!({"insert": "bench", "docs": std::mem::take(&mut docs)}));
        }
    }
    e.flush().unwrap();
    let t = Instant::now();
    let n = run(&e, j!({"count": "bench", "filter": {"user": "u17", "score": {"$gt": 5000}}}))["count"].clone();
    println!("scan+filter count over 100k: {:?} (count={n})", t.elapsed());
    let t = Instant::now();
    run(&e, j!({"createIndex": "bench", "index": {"paths": ["user", "score"]}}));
    println!("index build (user,score) 100k: {:?}", t.elapsed());
    e.flush().unwrap();
    let t = Instant::now();
    for i in 0..200 {
        run(&e, j!({"find": "bench", "filter": {"user": format!("u{}", i), "score": {"$gt": 5000}}}));
    }
    println!("indexed query (~50 rows) x200: {:?} per query", t.elapsed() / 200);
    // text
    let words: Vec<String> = (0..3000).map(|i| format!("w{i}")).collect();
    let mut rng = 12345u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut docs = Vec::new();
    for i in 0..20_000u64 {
        let sent: Vec<&str> = (0..20)
            .map(|_| {
                let z = (next() % 3000) as f64 / 3000.0;
                words[((z * z) * 3000.0) as usize % 3000].as_str()
            })
            .collect();
        docs.push(j!({"_id": i, "body": sent.join(" ")}));
        if docs.len() == 1000 {
            run(&e, j!({"insert": "text", "docs": std::mem::take(&mut docs)}));
        }
    }
    run(&e, j!({"createIndex": "text", "index": {"kind": "text", "paths": ["body"]}}));
    e.flush().unwrap();
    let t = Instant::now();
    let mut hits = 0;
    for i in 0..50 {
        let r = run(&e, j!({"find": "text", "filter": {"$text": format!("\"w{} w{}\"", (i * 37) % 300, (i * 91) % 300)}, "limit": 20}));
        hits += r["docs"].as_array().unwrap().len();
    }
    println!("text phrase query x50: {:?} per query (hits {hits})", t.elapsed() / 50);
    let t = Instant::now();
    let r = run(&e, j!({"aggregate": "bench", "pipeline": [{"$group": {"_id": "$user", "avg": {"$avg": "$score"}, "n": {"$count": {}}}}]}));
    println!("group by user over 100k: {:?} ({} groups)", t.elapsed(), r["docs"].as_array().unwrap().len());
    let _ = std::fs::remove_dir_all(&dir);
}
