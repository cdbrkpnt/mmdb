//! Memory primitives, the embedding runner and webhook triggers, with a
//! stub provider so no network or SDK is involved.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use mmdb_core::ai::{AiProvider, AskOptions, AskResult};
use mmdb_core::request::execute;
use mmdb_core::{Engine, EngineError, EngineOptions};
use mmdb_types::{json, Value};
use serde_json::json as j;

/// Character-trigram hashing into 16 dims: enough to rank by similarity.
struct StubProvider;
impl AiProvider for StubProvider {
    fn name(&self) -> String {
        "stub".into()
    }
    fn embed(&self, texts: &[String]) -> mmdb_core::Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|t| {
                let mut v = vec![0f32; 16];
                let s: Vec<char> = t.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
                for w in s.windows(3) {
                    let h = w.iter().fold(7u64, |h, c| h.wrapping_mul(31).wrapping_add(*c as u64));
                    v[(h % 16) as usize] += if (h >> 40) & 1 == 1 { 1.0 } else { -1.0 };
                }
                let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
                if n > 0.0 {
                    v.iter_mut().for_each(|x| *x /= n);
                }
                v
            })
            .collect())
    }
    fn embed_dims(&self) -> usize {
        16
    }
    fn ask(&self, _: &Engine, _: &str, _: &str, _: &AskOptions) -> mmdb_core::Result<AskResult> {
        Err(EngineError::Unsupported("stub".into()))
    }
}

fn engine(name: &str) -> (Engine, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("mmdb-core-ai-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let e = Engine::open(&dir, EngineOptions::default()).unwrap();
    e.set_ai(Some(Arc::new(StubProvider)));
    (e, dir)
}

fn run(e: &Engine, req: serde_json::Value) -> serde_json::Value {
    json::to_json(&execute(e, &json::from_json(&req).unwrap()).unwrap_or_else(|err| panic!("{req}: {err}")))
}

#[test]
fn remember_recall_forget() {
    let (e, dir) = engine("memory");
    run(&e, j!({"db": "agent", "remember": {"text": "The deployment pipeline runs on GitHub Actions every night", "metadata": {"topic": "ops"}}}));
    run(&e, j!({"db": "agent", "remember": {"text": "The customer prefers invoices in euros", "metadata": {"topic": "billing"}}}));
    let third = run(&e, j!({"db": "agent", "remember": "Nightly GitHub Actions deployment failed twice last week"}));
    assert!(third["id"].is_string());
    let r = run(&e, j!({"db": "agent", "recall": {"query": "github actions deployment", "k": 2}}));
    let mems = r["memories"].as_array().unwrap();
    assert_eq!(mems.len(), 2, "{r}");
    assert!(mems.iter().all(|m| m["text"].as_str().unwrap().contains("GitHub")), "{r}");
    assert!(mems[0]["score"].as_f64().unwrap() >= mems[1]["score"].as_f64().unwrap());
    assert!(mems[0].get("embedding").is_none());
    // filter on metadata
    let r = run(&e, j!({"db": "agent", "recall": {"query": "deployment", "filter": {"metadata.topic": "billing"}}}));
    assert_eq!(r["memories"].as_array().unwrap().len(), 1);
    assert_eq!(r["memories"][0]["metadata"]["topic"], "billing");
    // embed op
    let r = run(&e, j!({"embed": ["a", "b"]}));
    assert_eq!(r["dims"], 16);
    assert_eq!(r["vectors"].as_array().unwrap().len(), 2);
    // forget
    assert_eq!(run(&e, j!({"db": "agent", "forget": {"id": third["id"].clone()}}))["forgotten"], 1);
    assert_eq!(run(&e, j!({"db": "agent", "forget": {"filter": {"metadata.topic": "billing"}}}))["forgotten"], 1);
    assert_eq!(run(&e, j!({"db": "agent", "count": "memories"}))["count"], 1);
    // without a provider, recall falls back to text search
    e.set_ai(None);
    let r = run(&e, j!({"db": "agent", "recall": "pipeline"}));
    assert_eq!(r["memories"].as_array().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn embed_collections_are_vectorised_by_the_runner() {
    let (e, dir) = engine("embedrun");
    let c = run(&e, j!({"createCollection": "notes", "options": {"embed": {"paths": ["title", "body"], "into": "vec"}}}));
    assert_eq!(c["collection"]["embed"]["into"], "vec");
    // a vector index on the target path was created automatically
    let ix = run(&e, j!({"listIndexes": "notes"}));
    assert!(ix["indexes"].as_array().unwrap().iter().any(|i| i["kind"] == "vector" && i["path"] == "vec"), "{ix}");
    run(
        &e,
        j!({"insert": "notes", "docs": [{"_id": 1, "title": "Kubernetes upgrade plan", "body": "cluster nodes"}, {"_id": 2, "title": "Quarterly budget", "body": "finance"}]}),
    );
    let r = run(&e, j!({"runEmbeddings": true, "since": 0}));
    assert_eq!(r["embedded"], 2, "{r}");
    let d = run(&e, j!({"findOne": "notes", "filter": {"_id": 1}}));
    assert_eq!(d["doc"]["vec"]["$vector"].as_array().unwrap().len(), 16);
    assert!(d["doc"]["_embedHash"].is_string());
    // the runner's own write did not retrigger: a second pass embeds nothing
    let r2 = run(&e, j!({"runEmbeddings": true, "since": 0}));
    assert_eq!(r2["embedded"], 0, "{r2}");
    // changing the source text re-embeds, changing another field does not
    run(&e, j!({"update": "notes", "filter": {"_id": 2}, "patch": {"$set": {"title": "Kubernetes cost review"}}}));
    run(&e, j!({"update": "notes", "filter": {"_id": 1}, "patch": {"$set": {"owner": "ops"}}}));
    let r3 = run(&e, j!({"runEmbeddings": true, "since": r2["last"].as_i64().unwrap()}));
    assert_eq!(r3["embedded"], 1, "{r3}");
    // k-NN over the maintained vectors works
    let q = json::to_json(&execute(&e, &json::from_json(&j!({"embed": "kubernetes"})).unwrap()).unwrap())["vectors"][0].clone();
    let knn = run(&e, j!({"aggregate": "notes", "pipeline": [{"$knn": {"path": "vec", "query": q, "k": 2}}, {"$project": {"title": 1}}]}));
    assert_eq!(knn["docs"].as_array().unwrap().len(), 2);
    assert!(knn["docs"][0]["title"].as_str().unwrap().contains("Kubernetes"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn webhook_trigger_posts_changes() {
    let (e, dir) = engine("webhook");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let rec = received.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let mut buf = vec![0u8; 65536];
            let mut data = Vec::new();
            loop {
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&data).to_string();
                if let Some(idx) = text.find("\r\n\r\n") {
                    let len: usize =
                        text.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))).unwrap_or(0);
                    if data.len() >= idx + 4 + len {
                        rec.lock().unwrap().push(text[idx + 4..].to_string());
                        break;
                    }
                }
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok");
            if rec.lock().unwrap().len() >= 2 {
                break;
            }
        }
    });
    run(&e, j!({"insert": "events", "docs": [{"_id": "seed"}]}));
    let t = run(&e, j!({"createTrigger": "notify", "collection": "events", "webhook": format!("http://127.0.0.1:{port}/hook"), "on": ["insert"]}));
    assert_eq!(t["trigger"]["webhook"], format!("http://127.0.0.1:{port}/hook"));
    run(&e, j!({"insert": "events", "docs": [{"_id": "e1", "kind": "signup"}]}));
    run(&e, j!({"update": "events", "filter": {"_id": "e1"}, "patch": {"$set": {"kind": "login"}}}));
    let r = run(&e, j!({"runTriggers": true, "since": 0}));
    assert_eq!(r["fired"], 2, "{r}"); // seed insert + e1 insert; the update is not subscribed
    std::thread::sleep(std::time::Duration::from_millis(100));
    let got = received.lock().unwrap().clone();
    assert_eq!(got.len(), 2, "{got:?}");
    let body: serde_json::Value = serde_json::from_str(&got[1]).unwrap();
    assert_eq!(body["op"], "insert");
    assert_eq!(body["collection"], "default.events");
    assert_eq!(body["doc"]["kind"], "signup");
    assert!(body["ts"].is_number());
    // a trigger needs a function or a webhook; bad URLs are rejected
    let err = execute(&e, &json::from_json(&j!({"createTrigger": "bad", "collection": "events", "webhook": "ftp://x"})).unwrap()).unwrap_err();
    assert!(err.to_string().contains("http"), "{err}");
    let _ = Value::Null;
    let _ = std::fs::remove_dir_all(&dir);
}
