use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mmdb_core::request::execute;
use mmdb_core::{Engine, EngineOptions};
use mmdb_repl::{start, RaftConfig, RaftHandle};
use mmdb_types::json;
use serde_json::{json as j, Value as J};

fn free_port() -> SocketAddr {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap()
}

fn open(dir: &std::path::Path) -> Arc<Engine> {
    Arc::new(
        Engine::open(
            dir,
            EngineOptions { store: mmdb_kernel::StoreOptions { durability: mmdb_kernel::Durability::OsBuffer, ..Default::default() }, ..Default::default() },
        )
        .unwrap(),
    )
}

async fn run(e: &Arc<Engine>, req: J) -> Result<J, mmdb_core::EngineError> {
    let e = e.clone();
    tokio::task::spawn_blocking(move || {
        let v = json::from_json(&req).unwrap();
        execute(&e, &v).map(|out| json::to_json(&out))
    })
    .await
    .unwrap()
}

async fn wait_leader(handles: &[Option<RaftHandle>]) -> usize {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        for (i, h) in handles.iter().enumerate() {
            if let Some(h) = h {
                if h.is_leader() {
                    return i;
                }
            }
        }
        assert!(Instant::now() < deadline, "no leader elected");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_count(e: &Arc<Engine>, coll: &str, n: i64) {
    wait_for(e, j!({"count": coll}), |r| r["count"] == n).await;
}

async fn wait_for(e: &Arc<Engine>, req: J, ok: impl Fn(&J) -> bool) -> J {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(r) = run(e, req.clone()).await {
            if ok(&r) {
                return r;
            }
        }
        assert!(Instant::now() < deadline, "replica never satisfied {req}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_node_cluster_replicates_and_fails_over() {
    let base = std::env::temp_dir().join(format!("mmdb-raft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let addrs: Vec<SocketAddr> = (0..3).map(|_| free_port()).collect();
    let engines: Vec<Arc<Engine>> = (0..3).map(|i| open(&base.join(format!("n{i}")))).collect();
    let mut handles: Vec<Option<RaftHandle>> = Vec::new();
    for i in 0..3u64 {
        let cfg = RaftConfig {
            node_id: i + 1,
            listen: addrs[i as usize],
            peers: (0..3u64).filter(|p| *p != i).map(|p| (p + 1, addrs[p as usize])).collect(),
            data_dir: base.join(format!("n{i}")),
            ..Default::default()
        };
        handles.push(Some(start(engines[i as usize].clone(), cfg).await.unwrap()));
    }
    let leader = wait_leader(&handles).await;
    // followers refuse writes
    let follower = (0..3).find(|i| *i != leader).unwrap();
    let err = run(&engines[follower], j!({"insert": "docs", "docs": [{"_id": "x"}]})).await.unwrap_err();
    assert!(matches!(err, mmdb_core::EngineError::ReadOnly), "{err}");
    // writes through the leader replicate
    for i in 0..20 {
        run(&engines[leader], j!({"insert": "docs", "docs": [{"_id": i, "v": i * 2}]})).await.unwrap();
    }
    run(&engines[leader], j!({"createIndex": "docs", "index": {"paths": ["v"]}})).await.unwrap();
    run(&engines[leader], j!({"update": "docs", "filter": {"_id": 3}, "patch": {"$set": {"v": 999}}})).await.unwrap();
    for engine in engines.iter().take(3) {
        wait_count(engine, "docs", 20).await;
        wait_for(engine, j!({"find": "docs", "filter": {"v": 999}}), |r| r["docs"][0]["_id"] == 3).await;
        wait_for(engine, j!({"explain": true, "find": "docs", "filter": {"v": {"$gt": 10}}}), |r| {
            r["plan"]["plan"].as_str().map(|p| p.contains("index")).unwrap_or(false)
        })
        .await;
    }
    // kill the leader; a new one takes over and writes continue
    handles[leader].as_ref().unwrap().shutdown();
    handles[leader] = None;
    let new_leader = wait_leader(&handles).await;
    assert_ne!(new_leader, leader);
    for i in 20..30 {
        run(&engines[new_leader], j!({"insert": "docs", "docs": [{"_id": i}]})).await.unwrap();
    }
    let other = (0..3).find(|i| *i != leader && *i != new_leader).unwrap();
    wait_count(&engines[other], "docs", 30).await;
    // the dead node is read-only and stale
    assert_eq!(run(&engines[leader], j!({"count": "docs"})).await.unwrap()["count"], 20);
    let st = handles[new_leader].as_ref().unwrap().status();
    assert_eq!(st["role"], "leader");
    for h in handles.iter().flatten() {
        h.shutdown();
    }
    let _ = std::fs::remove_dir_all(&base);
}

fn cfg_for(i: u64, addrs: &[SocketAddr], base: &std::path::Path, keep_tail: usize) -> RaftConfig {
    RaftConfig {
        node_id: i + 1,
        listen: addrs[i as usize],
        peers: (0..addrs.len() as u64).filter(|p| *p != i).map(|p| (p + 1, addrs[p as usize])).collect(),
        data_dir: base.join(format!("n{i}")),
        keep_tail,
    }
}

/// Open an engine on a directory that another engine just released; the
/// old one's tasks are aborted asynchronously, so retry on the lock briefly.
async fn reopen(dir: &std::path::Path) -> Arc<Engine> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match Engine::open(
            dir,
            EngineOptions { store: mmdb_kernel::StoreOptions { durability: mmdb_kernel::Durability::OsBuffer, ..Default::default() }, ..Default::default() },
        ) {
            Ok(e) => return Arc::new(e),
            Err(e) => {
                assert!(Instant::now() < deadline, "could not reopen {}: {e}", dir.display());
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compaction_and_snapshot_catch_up_a_restarted_follower() {
    let base = std::env::temp_dir().join(format!("mmdb-raft-snap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let addrs: Vec<SocketAddr> = (0..3).map(|_| free_port()).collect();
    let mut engines: Vec<Option<Arc<Engine>>> = (0..3).map(|i| Some(open(&base.join(format!("n{i}"))))).collect();
    let mut handles: Vec<Option<RaftHandle>> = Vec::new();
    for i in 0..3u64 {
        handles.push(Some(start(engines[i as usize].as_ref().unwrap().clone(), cfg_for(i, &addrs, &base, 50)).await.unwrap()));
    }
    let leader = wait_leader(&handles).await;
    let le = engines[leader].as_ref().unwrap().clone();
    // a little data everyone has
    for i in 0..20 {
        run(&le, j!({"insert": "docs", "docs": [{"_id": i, "v": i}]})).await.unwrap();
    }
    run(&le, j!({"createIndex": "docs", "index": {"paths": ["v"]}})).await.unwrap();
    for e in engines.iter().flatten() {
        wait_count(e, "docs", 20).await;
    }
    // stop one follower and release its store
    let stopped = (0..3).find(|i| *i != leader).unwrap();
    let stopped_last = handles[stopped].as_ref().unwrap().status()["lastIndex"].as_u64().unwrap();
    handles[stopped].as_ref().unwrap().shutdown();
    handles[stopped] = None;
    engines[stopped] = None;
    // the leader keeps going: 3000 writes, far past keep_tail = 50
    for i in 20..3020 {
        run(&le, j!({"insert": "docs", "docs": [{"_id": i, "v": i}]})).await.unwrap();
    }
    run(&le, j!({"update": "docs", "filter": {"_id": 7}, "patch": {"$set": {"v": 777}}})).await.unwrap();
    // compaction must have moved past the stopped follower's position
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let st = handles[leader].as_ref().unwrap().status();
        let snap = st["snapshotIndex"].as_u64().unwrap();
        if snap > stopped_last {
            assert!(st["firstIndex"].as_u64().unwrap() > stopped_last, "{st}");
            break;
        }
        assert!(Instant::now() < deadline, "leader never compacted past {stopped_last}: {st}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // the live follower also compacts (it only needs its own applied index)
    let live = (0..3).find(|i| *i != leader && *i != stopped).unwrap();
    wait_count(engines[live].as_ref().unwrap(), "docs", 3020).await;
    // restart the stopped follower on its own directory: it needs a snapshot
    let e2 = reopen(&base.join(format!("n{stopped}"))).await;
    assert_eq!(run(&e2, j!({"count": "docs"})).await.unwrap()["count"], 20, "stale before catch-up");
    let h2 = start(e2.clone(), cfg_for(stopped as u64, &addrs, &base, 50)).await.unwrap();
    // a restarted node resumes from its persisted applied index, not 0
    assert!(h2.status()["appliedIndex"].as_u64().unwrap() > 0, "{}", h2.status());
    handles[stopped] = Some(h2);
    engines[stopped] = Some(e2.clone());
    wait_count(&e2, "docs", 3020).await;
    wait_for(&e2, j!({"findOne": "docs", "filter": {"_id": 7}}), |r| r["doc"]["v"] == 777).await;
    wait_for(&e2, j!({"findOne": "docs", "filter": {"_id": 3019}}), |r| r["doc"]["v"] == 3019).await;
    // the index definition came with the snapshot (catalog reloaded)
    wait_for(&e2, j!({"explain": true, "find": "docs", "filter": {"v": {"$gt": 10}}}), |r| {
        r["plan"]["plan"].as_str().map(|p| p.contains("index")).unwrap_or(false)
    })
    .await;
    let st = handles[stopped].as_ref().unwrap().status();
    assert!(st["snapshotIndex"].as_u64().unwrap() > 0, "{st}");
    assert!(st["snapshotIndex"].as_u64().unwrap() > stopped_last, "{st}");
    // and it keeps replicating normally afterwards (re-resolve the leader in
    // case an election happened meanwhile)
    let leader = wait_leader(&handles).await;
    let le = engines[leader].as_ref().unwrap().clone();
    run(&le, j!({"insert": "docs", "docs": [{"_id": 9999, "v": 1}]})).await.unwrap();
    wait_count(&e2, "docs", 3021).await;
    // the leader's log is small
    let st = handles[leader].as_ref().unwrap().status();
    assert!(st["lastIndex"].as_u64().unwrap() - st["firstIndex"].as_u64().unwrap() < 200, "{st}");
    for h in handles.iter().flatten() {
        h.shutdown();
    }
    let _ = std::fs::remove_dir_all(&base);
}
