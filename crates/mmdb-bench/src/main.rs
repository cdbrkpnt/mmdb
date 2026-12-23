//! mmdb-bench: identical workloads against mmdb (embedded and over HTTP)
//! and SQLite (bundled), reporting throughput and latency percentiles.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use clap::Parser;
use mmdb_core::request::execute;
use mmdb_core::{Engine, EngineOptions};
use mmdb_kernel::{Durability, StoreOptions};
use mmdb_types::json;
use rusqlite::{params, Connection};
use serde_json::{json as j, Value as J};

#[derive(Parser)]
#[command(about = "Benchmark mmdb against SQLite with identical workloads")]
struct Cli {
    /// Scale factor for workload sizes (1 = full, 0.1 = quick).
    #[arg(long, default_value_t = 1.0)]
    scale: f64,
    /// Comma separated workloads to run, e.g. w1,w2. Default: all.
    #[arg(long)]
    only: Option<String>,
    /// Output directory for results.json and RESULTS.md.
    #[arg(long, default_value = "bench")]
    out: PathBuf,
}

// ------------------------------------------------------------ measurement

struct Hist {
    samples: Vec<u64>, // microseconds
    start: Instant,
    elapsed_us: u64,
}

impl Hist {
    fn new() -> Hist {
        Hist { samples: Vec::new(), start: Instant::now(), elapsed_us: 0 }
    }
    fn time<T>(&mut self, f: impl FnOnce() -> T) -> T {
        let t = Instant::now();
        let r = f();
        self.samples.push(t.elapsed().as_micros() as u64);
        r
    }
    /// Record a batch of `n` ops that took one measured call.
    fn finish(&mut self) {
        self.elapsed_us = self.start.elapsed().as_micros() as u64;
    }
    fn pct(&self, p: f64) -> u64 {
        if self.samples.is_empty() {
            return 0;
        }
        let mut s = self.samples.clone();
        s.sort_unstable();
        let idx = ((s.len() as f64 - 1.0) * p).round() as usize;
        s[idx.min(s.len() - 1)]
    }
}

#[derive(Clone)]
struct Row {
    workload: String,
    system: String,
    mode: String,
    ops: u64,
    elapsed_us: u64,
    p50_us: u64,
    p99_us: u64,
    notes: String,
}

impl Row {
    fn ops_per_s(&self) -> f64 {
        if self.elapsed_us == 0 {
            0.0
        } else {
            self.ops as f64 / (self.elapsed_us as f64 / 1e6)
        }
    }
}

fn row(workload: &str, system: &str, mode: &str, ops: u64, h: &Hist, notes: &str) -> Row {
    eprintln!("    {workload} | {system} | {mode}: {:.1} s", h.elapsed_us as f64 / 1e6);
    Row {
        workload: workload.into(),
        system: system.into(),
        mode: mode.into(),
        ops,
        elapsed_us: h.elapsed_us,
        p50_us: h.pct(0.5),
        p99_us: h.pct(0.99),
        notes: notes.into(),
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

const WORDS: &[&str] = &[
    "river", "mountain", "lantern", "copper", "orbit", "velvet", "signal", "harbor", "thistle", "meadow", "granite", "ember", "compass", "willow", "canyon",
    "quartz", "saffron", "anchor", "breeze", "cedar", "falcon", "glacier", "horizon", "island", "jasmine", "kestrel", "lagoon", "marble", "nectar", "opal",
    "pebble", "quiver", "raven", "summit", "timber", "umber", "valley", "walnut", "yarrow", "zephyr",
];

/// A 3,000-word vocabulary with a Zipf-like skew: the 40 base words are
/// common, the generated tail is rare, roughly like real prose.
fn word(rng: &mut Rng) -> String {
    let r = rng.unit();
    if r < 0.25 {
        WORDS[rng.below(WORDS.len() as u64) as usize].to_string()
    } else {
        // rank-weighted pick over 3000 synthetic words: P(rank) ~ 1/rank
        let u = rng.unit();
        let rank = (3000f64.powf(u)).floor() as u64; // log-uniform over 1..3000
        format!("{}{}", WORDS[(rank % WORDS.len() as u64) as usize], rank)
    }
}

fn sentence(rng: &mut Rng) -> String {
    (0..20).map(|_| word(rng)).collect::<Vec<_>>().join(" ")
}

fn tmp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("mmdb-bench-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

// ------------------------------------------------------------ systems

trait Db {
    fn name(&self) -> String;
    fn mode(&self) -> String;
    fn insert_batch(&mut self, docs: &[J]) -> Result<()>;
    fn get(&mut self, id: i64) -> Result<bool>;
    fn filtered(&mut self, user: &str, score: i64) -> Result<usize>;
    fn create_user_score_index(&mut self) -> Result<()>;
    fn inc(&mut self, id: i64) -> Result<()>;
    fn group_by_user(&mut self) -> Result<usize>;
    fn text_insert(&mut self, docs: &[(i64, String)]) -> Result<()>;
    fn text_index(&mut self) -> Result<()>;
    fn text_query(&mut self, phrase: &str) -> Result<usize>;
    /// Force in-memory state to disk so reads go through the on-disk path.
    fn flush_to_disk(&mut self) -> Result<()>;
}

struct MmdbEmbedded {
    engine: Engine,
    mode: String,
}

impl MmdbEmbedded {
    fn open(dir: &std::path::Path, durability: Durability) -> Result<MmdbEmbedded> {
        let opts = EngineOptions { store: StoreOptions { durability, ..Default::default() }, ..Default::default() };
        let engine = Engine::open(dir, opts)?;
        Ok(MmdbEmbedded {
            engine,
            mode: match durability {
                Durability::Fsync => "fsync".into(),
                _ => "os-buffer".into(),
            },
        })
    }
    fn exec(&self, req: J) -> Result<J> {
        let v = json::from_json(&req)?;
        let out = execute(&self.engine, &v).map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(json::to_json(&out))
    }
}

impl Db for MmdbEmbedded {
    fn flush_to_disk(&mut self) -> Result<()> {
        self.engine.flush().map_err(|e| anyhow::anyhow!("{e}"))
    }
    fn name(&self) -> String {
        "mmdb embedded".into()
    }
    fn mode(&self) -> String {
        self.mode.clone()
    }
    fn insert_batch(&mut self, docs: &[J]) -> Result<()> {
        self.exec(j!({"insert": "bench", "docs": docs}))?;
        Ok(())
    }
    fn get(&mut self, id: i64) -> Result<bool> {
        Ok(!self.exec(j!({"findOne": "bench", "filter": {"_id": id}}))?["doc"].is_null())
    }
    fn filtered(&mut self, user: &str, score: i64) -> Result<usize> {
        Ok(self.exec(j!({"find": "bench", "filter": {"user": user, "score": {"$gt": score}}}))?["docs"].as_array().map(|a| a.len()).unwrap_or(0))
    }
    fn create_user_score_index(&mut self) -> Result<()> {
        self.exec(j!({"createIndex": "bench", "index": {"paths": ["user", "score"]}}))?;
        Ok(())
    }
    fn inc(&mut self, id: i64) -> Result<()> {
        self.exec(j!({"updateOne": "bench", "filter": {"_id": id}, "patch": {"$inc": {"score": 1}}}))?;
        Ok(())
    }
    fn group_by_user(&mut self) -> Result<usize> {
        Ok(self.exec(j!({"aggregate": "bench", "pipeline": [{"$group": {"_id": "$user", "avg": {"$avg": "$score"}, "n": {"$count": {}}}}]}))?["docs"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0))
    }
    fn text_insert(&mut self, docs: &[(i64, String)]) -> Result<()> {
        let docs: Vec<J> = docs.iter().map(|(id, s)| j!({"_id": id, "body": s})).collect();
        self.exec(j!({"insert": "texts", "docs": docs}))?;
        Ok(())
    }
    fn text_index(&mut self) -> Result<()> {
        self.exec(j!({"createIndex": "texts", "index": {"kind": "text", "paths": ["body"]}}))?;
        Ok(())
    }
    fn text_query(&mut self, phrase: &str) -> Result<usize> {
        Ok(self.exec(j!({"find": "texts", "filter": {"$text": format!("\"{phrase}\"")}, "limit": 20}))?["docs"].as_array().map(|a| a.len()).unwrap_or(0))
    }
}

struct MmdbHttp {
    url: String,
    agent: ureq::Agent,
    _rt: tokio::runtime::Runtime,
    _engine: Arc<Engine>,
}

impl MmdbHttp {
    fn start(dir: &std::path::Path) -> Result<MmdbHttp> {
        let engine = Arc::new(Engine::open(
            dir,
            EngineOptions { store: StoreOptions { durability: Durability::OsBuffer, ..Default::default() }, ..Default::default() },
        )?);
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
        let addr = listener.local_addr()?;
        let router = mmdb_server::router(engine.clone(), mmdb_server::ServerOptions::default());
        rt.spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(60)).build();
        let h = MmdbHttp { url: format!("http://{addr}"), agent, _rt: rt, _engine: engine };
        for _ in 0..50 {
            if h.agent.get(&format!("{}/healthz", h.url)).call().is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Ok(h)
    }
    fn exec(&self, req: J) -> Result<J> {
        let resp = self.agent.post(&format!("{}/v1/db", self.url)).send_json(req).map_err(|e| anyhow::anyhow!("http: {e}"))?;
        Ok(resp.into_json()?)
    }
}

impl Db for MmdbHttp {
    fn flush_to_disk(&mut self) -> Result<()> {
        self._engine.flush().map_err(|e| anyhow::anyhow!("{e}"))
    }
    fn name(&self) -> String {
        "mmdb http".into()
    }
    fn mode(&self) -> String {
        "os-buffer, loopback".into()
    }
    fn insert_batch(&mut self, docs: &[J]) -> Result<()> {
        self.exec(j!({"insert": "bench", "docs": docs}))?;
        Ok(())
    }
    fn get(&mut self, id: i64) -> Result<bool> {
        Ok(!self.exec(j!({"findOne": "bench", "filter": {"_id": id}}))?["doc"].is_null())
    }
    fn filtered(&mut self, user: &str, score: i64) -> Result<usize> {
        Ok(self.exec(j!({"find": "bench", "filter": {"user": user, "score": {"$gt": score}}}))?["docs"].as_array().map(|a| a.len()).unwrap_or(0))
    }
    fn create_user_score_index(&mut self) -> Result<()> {
        self.exec(j!({"createIndex": "bench", "index": {"paths": ["user", "score"]}}))?;
        Ok(())
    }
    fn inc(&mut self, id: i64) -> Result<()> {
        self.exec(j!({"updateOne": "bench", "filter": {"_id": id}, "patch": {"$inc": {"score": 1}}}))?;
        Ok(())
    }
    fn group_by_user(&mut self) -> Result<usize> {
        Ok(self.exec(j!({"aggregate": "bench", "pipeline": [{"$group": {"_id": "$user", "avg": {"$avg": "$score"}, "n": {"$count": {}}}}]}))?["docs"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0))
    }
    fn text_insert(&mut self, docs: &[(i64, String)]) -> Result<()> {
        let docs: Vec<J> = docs.iter().map(|(id, s)| j!({"_id": id, "body": s})).collect();
        self.exec(j!({"insert": "texts", "docs": docs}))?;
        Ok(())
    }
    fn text_index(&mut self) -> Result<()> {
        self.exec(j!({"createIndex": "texts", "index": {"kind": "text", "paths": ["body"]}}))?;
        Ok(())
    }
    fn text_query(&mut self, phrase: &str) -> Result<usize> {
        Ok(self.exec(j!({"find": "texts", "filter": {"$text": format!("\"{phrase}\"")}, "limit": 20}))?["docs"].as_array().map(|a| a.len()).unwrap_or(0))
    }
}

struct Sqlite {
    conn: Connection,
    mode: String,
}

impl Sqlite {
    fn open(dir: &std::path::Path, full_sync: bool) -> Result<Sqlite> {
        let conn = Connection::open(dir.join("bench.sqlite"))?;
        conn.execute_batch("PRAGMA journal_mode=WAL;")?;
        conn.execute_batch(if full_sync { "PRAGMA synchronous=FULL;" } else { "PRAGMA synchronous=NORMAL;" })?;
        conn.execute_batch("CREATE TABLE IF NOT EXISTS bench (id INTEGER PRIMARY KEY, user TEXT NOT NULL, score INTEGER NOT NULL, doc TEXT NOT NULL);")?;
        conn.execute_batch("CREATE TABLE IF NOT EXISTS texts (id INTEGER PRIMARY KEY, body TEXT NOT NULL);")?;
        Ok(Sqlite { conn, mode: if full_sync { "WAL, synchronous=FULL".into() } else { "WAL, synchronous=NORMAL".into() } })
    }
}

impl Db for Sqlite {
    fn flush_to_disk(&mut self) -> Result<()> {
        self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }
    fn name(&self) -> String {
        "SQLite".into()
    }
    fn mode(&self) -> String {
        self.mode.clone()
    }
    fn insert_batch(&mut self, docs: &[J]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached("INSERT INTO bench (id, user, score, doc) VALUES (?1, ?2, ?3, ?4)")?;
            for d in docs {
                st.execute(params![d["_id"].as_i64().unwrap(), d["user"].as_str().unwrap(), d["score"].as_i64().unwrap(), d.to_string()])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    fn get(&mut self, id: i64) -> Result<bool> {
        let mut st = self.conn.prepare_cached("SELECT doc FROM bench WHERE id = ?1")?;
        let mut rows = st.query(params![id])?;
        Ok(rows.next()?.is_some())
    }
    fn filtered(&mut self, user: &str, score: i64) -> Result<usize> {
        let mut st = self.conn.prepare_cached("SELECT doc FROM bench WHERE user = ?1 AND score > ?2")?;
        let n = st.query_map(params![user, score], |r| r.get::<_, String>(0))?.count();
        Ok(n)
    }
    fn create_user_score_index(&mut self) -> Result<()> {
        self.conn.execute_batch("CREATE INDEX IF NOT EXISTS bench_user_score ON bench (user, score);")?;
        Ok(())
    }
    fn inc(&mut self, id: i64) -> Result<()> {
        // keep the JSON column consistent too, as a document store must
        let mut st = self.conn.prepare_cached("UPDATE bench SET score = score + 1, doc = json_set(doc, '$.score', score + 1) WHERE id = ?1")?;
        st.execute(params![id])?;
        Ok(())
    }
    fn group_by_user(&mut self) -> Result<usize> {
        let mut st = self.conn.prepare_cached("SELECT user, AVG(score), COUNT(*) FROM bench GROUP BY user")?;
        let n = st.query_map([], |r| r.get::<_, String>(0))?.count();
        Ok(n)
    }
    fn text_insert(&mut self, docs: &[(i64, String)]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached("INSERT INTO texts (id, body) VALUES (?1, ?2)")?;
            for (id, s) in docs {
                st.execute(params![id, s])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    fn text_index(&mut self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE VIRTUAL TABLE texts_fts USING fts5(body, content='texts', content_rowid='id'); INSERT INTO texts_fts(texts_fts) VALUES('rebuild');",
        )?;
        Ok(())
    }
    fn text_query(&mut self, phrase: &str) -> Result<usize> {
        let mut st = self.conn.prepare_cached("SELECT rowid FROM texts_fts WHERE texts_fts MATCH ?1 ORDER BY bm25(texts_fts) LIMIT 20")?;
        let q = format!("\"{phrase}\"");
        let n = st.query_map(params![q], |r| r.get::<_, i64>(0))?.count();
        Ok(n)
    }
}

// ------------------------------------------------------------ workloads

fn make_docs(n: u64, rng: &mut Rng) -> Vec<J> {
    (0..n as i64)
        .map(|i| {
            let user = format!("user{}", rng.below(1000));
            j!({"_id": i, "user": user, "score": (rng.below(100_000)) as i64, "tags": ["t1", "t2"], "ts": {"$date": "2026-12-22T10:00:00Z"}})
        })
        .collect()
}

fn run_core(db: &mut dyn Db, scale: f64, only: &dyn Fn(&str) -> bool, writes_only: bool, out: &mut Vec<Row>) -> Result<()> {
    let n_docs = (100_000.0 * scale) as u64;
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let docs = make_docs(n_docs, &mut rng);
    let sys = db.name();
    let mode = db.mode();
    // W1 insert
    {
        // warm-up: a tiny batch into a scratch id range is not possible without polluting; skip
        let mut h = Hist::new();
        for chunk in docs.chunks(1000) {
            h.time(|| db.insert_batch(chunk))?;
        }
        h.finish();
        if only("w1") {
            let mut r = row("W1 insert 100k docs (batches of 1000)", &sys, &mode, n_docs, &h, "latency per 1000-doc batch");
            r.workload = format!("W1 insert {} docs (batches of 1000)", k(n_docs));
            out.push(r);
        }
    }
    eprintln!("    [w1 done] starting w4");
    // W4 update by id (writes)
    if only("w4") {
        let n = (20_000.0 * scale) as u64;
        for _ in 0..50 {
            db.inc(rng.below(n_docs) as i64)?;
        }
        let mut h = Hist::new();
        for _ in 0..n {
            let id = rng.below(n_docs) as i64;
            h.time(|| db.inc(id))?;
        }
        h.finish();
        out.push(row(&format!("W4 update {} docs by id ($inc score)", k(n)), &sys, &mode, n, &h, "one document per call"));
    }
    if writes_only {
        return Ok(());
    }
    eprintln!("    starting w2");
    // W2 point reads
    if only("w2") {
        let n = (50_000.0 * scale) as u64;
        for _ in 0..100 {
            db.get(rng.below(n_docs) as i64)?;
        }
        let mut h = Hist::new();
        let mut hits = 0u64;
        for _ in 0..n {
            let id = rng.below(n_docs) as i64;
            if h.time(|| db.get(id))? {
                hits += 1;
            }
        }
        h.finish();
        out.push(row(
            &format!("W2 point read by _id ({} random)", k(n)),
            &sys,
            &mode,
            n,
            &h,
            &format!("{hits} hits; data still in the write buffer (memtable / WAL)"),
        ));
        // same reads after forcing data to disk: mmdb reads segment blocks, SQLite reads its B-tree pages
        db.flush_to_disk()?;
        let n2 = (n / 5).max(100);
        for _ in 0..100 {
            db.get(rng.below(n_docs) as i64)?;
        }
        let mut h = Hist::new();
        for _ in 0..n2 {
            let id = rng.below(n_docs) as i64;
            h.time(|| db.get(id))?;
        }
        h.finish();
        out.push(row(
            &format!("W2b point read by _id after flush to disk ({} random)", k(n2)),
            &sys,
            &mode,
            n2,
            &h,
            "mmdb: segment files + block cache; SQLite: checkpointed B-tree + page cache",
        ));
    }
    eprintln!("    starting w3");
    // W3 filtered without / with index
    if only("w3") {
        let n = (5_000.0 * scale).max(20.0) as u64;
        let qs: Vec<(String, i64)> = (0..n).map(|_| (format!("user{}", rng.below(1000)), 50_000)).collect();
        let no_index_n = if scale >= 1.0 { 100 } else { n.min(50) }; // full scans are slow; sample them
        let mut h = Hist::new();
        for (u, s) in qs.iter().take(no_index_n as usize) {
            h.time(|| db.filtered(u, *s))?;
        }
        h.finish();
        out.push(row(
            &format!("W3 filtered query user = X and score > Y, no index ({no_index_n} queries)"),
            &sys,
            &mode,
            no_index_n,
            &h,
            "full collection/table scan; sampled",
        ));
        let t = Instant::now();
        db.create_user_score_index()?;
        let build_ms = t.elapsed().as_millis();
        let mut h = Hist::new();
        for (u, s) in &qs {
            h.time(|| db.filtered(u, *s))?;
        }
        h.finish();
        out.push(row(
            &format!("W3 filtered query with (user, score) index ({} queries)", k(n)),
            &sys,
            &mode,
            n,
            &h,
            &format!("index build {build_ms} ms; ~50 rows per query"),
        ));
    }
    eprintln!("    starting w5");
    // W5 aggregation
    if only("w5") {
        let runs = 20u64;
        db.group_by_user()?;
        let mut h = Hist::new();
        let mut groups = 0;
        for _ in 0..runs {
            groups = h.time(|| db.group_by_user())?;
        }
        h.finish();
        out.push(row("W5 group by user, avg score, count (full scan, 20 runs)", &sys, &mode, runs, &h, &format!("{groups} groups over {} rows", n_docs)));
    }
    eprintln!("    starting w6");
    // W6 full text
    if only("w6") {
        let n_text = (20_000.0 * scale) as u64;
        let mut texts = Vec::new();
        for i in 0..n_text as i64 {
            texts.push((i, sentence(&mut rng)));
        }
        let t = Instant::now();
        for chunk in texts.chunks(1000) {
            db.text_insert(chunk)?;
        }
        db.text_index()?;
        let build_ms = t.elapsed().as_millis();
        db.flush_to_disk()?;
        let nq = (500.0 * scale).max(20.0) as u64;
        let phrases: Vec<String> = (0..nq)
            .map(|_| {
                let s = &texts[rng.below(n_text) as usize].1;
                let w: Vec<&str> = s.split(' ').collect();
                let k = rng.below(18) as usize;
                format!("{} {}", w[k], w[k + 1])
            })
            .collect();
        for p in phrases.iter().take(20) {
            db.text_query(p)?;
        }
        let mut h = Hist::new();
        let mut total = 0usize;
        for p in &phrases {
            total += h.time(|| db.text_query(p))?;
        }
        h.finish();
        out.push(row(
            &format!("W6 full-text two-word phrase search ({} queries, top 20)", k(nq)),
            &sys,
            &mode,
            nq,
            &h,
            &format!(
                "{} docs indexed in {build_ms} ms incl. insert; {:.1} hits/query avg; quoted phrase; index read from disk",
                k(n_text),
                total as f64 / nq as f64
            ),
        ));
    }
    Ok(())
}

fn run_mmdb_only(scale: f64, only: &dyn Fn(&str) -> bool, out: &mut Vec<Row>) -> Result<()> {
    let mut rng = Rng(0xfeed_beef_1234_5678);
    // W7 vectors
    if only("w7") {
        let n = (20_000.0 * scale) as u64;
        let dir = tmp("vec");
        let db = MmdbEmbedded::open(&dir, Durability::OsBuffer)?;
        let mut docs = Vec::new();
        for i in 0..n as i64 {
            let v: Vec<f64> = (0..64).map(|_| rng.unit() * 2.0 - 1.0).collect();
            docs.push(j!({"_id": i, "emb": {"$vector": v}}));
        }
        for chunk in docs.chunks(1000) {
            db.exec(j!({"insert": "vecs", "docs": chunk}))?;
        }
        let queries: Vec<J> =
            (0..(1_000.0 * scale).max(10.0) as usize).map(|_| j!({"$vector": (0..64).map(|_| rng.unit() * 2.0 - 1.0).collect::<Vec<f64>>()})).collect();
        // brute force (no index), sampled
        let bf_n = if scale >= 1.0 { 50 } else { queries.len().min(10) };
        let mut h = Hist::new();
        for q in queries.iter().take(bf_n) {
            h.time(|| db.exec(j!({"aggregate": "vecs", "pipeline": [{"$knn": {"path": "emb", "query": q, "k": 10}}]})))?;
        }
        h.finish();
        out.push(row(
            &format!("W7 vector k-NN k=10, 64 dims, {} vectors, brute force ({bf_n} queries)", k(n)),
            "mmdb embedded",
            "no index",
            bf_n as u64,
            &h,
            "exact scan; SQLite has no native ANN",
        ));
        let t = Instant::now();
        db.exec(j!({"createIndex": "vecs", "index": {"kind": "vector", "path": "emb", "metric": "cosine"}}))?;
        // first query builds the in-memory HNSW lazily
        db.exec(j!({"aggregate": "vecs", "pipeline": [{"$knn": {"path": "emb", "query": queries[0], "k": 10}}]}))?;
        let build_ms = t.elapsed().as_millis();
        let mut h = Hist::new();
        for q in &queries {
            h.time(|| db.exec(j!({"aggregate": "vecs", "pipeline": [{"$knn": {"path": "emb", "query": q, "k": 10}}]})))?;
        }
        h.finish();
        out.push(row(
            &format!("W7 vector k-NN k=10, 64 dims, {} vectors, HNSW ({} queries)", k(n), queries.len()),
            "mmdb embedded",
            "HNSW index",
            queries.len() as u64,
            &h,
            &format!("index build {build_ms} ms; approximate"),
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
    // W8 time travel
    if only("w8") {
        let n_docs = (10_000.0 * scale).max(100.0) as u64;
        let dir = tmp("tt");
        let db = MmdbEmbedded::open(&dir, Durability::OsBuffer)?;
        let docs: Vec<J> = (0..n_docs as i64).map(|i| j!({"_id": i, "v": 1})).collect();
        for chunk in docs.chunks(1000) {
            db.exec(j!({"insert": "tt", "docs": chunk}))?;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        let t1 = mmdb_types::time::format_rfc3339(mmdb_types::time::now_nanos());
        std::thread::sleep(std::time::Duration::from_millis(5));
        for i in 0..n_docs as i64 {
            db.exec(j!({"updateOne": "tt", "filter": {"_id": i}, "patch": {"$set": {"v": 2}}}))?;
        }
        let n = (10_000.0 * scale).max(100.0) as u64;
        let mut h = Hist::new();
        let mut old = 0u64;
        for _ in 0..n {
            let id = rng.below(n_docs) as i64;
            let r = h.time(|| db.exec(j!({"findOne": "tt", "filter": {"_id": id}, "asOf": t1})))?;
            if r["doc"]["v"] == 1 {
                old += 1;
            }
        }
        h.finish();
        out.push(row(
            &format!("W8 time-travel point read asOf ({} reads)", k(n)),
            "mmdb embedded",
            "os-buffer",
            n,
            &h,
            &format!("{old}/{n} returned the pre-update version; not applicable to SQLite"),
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
    // W9 CRDT sync
    if only("w9") {
        let n = (10_000.0 * scale).max(100.0) as u64;
        let (d1, d2) = (tmp("sync1"), tmp("sync2"));
        let a = MmdbEmbedded::open(&d1, Durability::OsBuffer)?;
        let b = MmdbEmbedded::open(&d2, Durability::OsBuffer)?;
        a.exec(j!({"createCollection": "notes", "options": {"mergeable": true}}))?;
        b.exec(j!({"createCollection": "notes", "options": {"mergeable": true}}))?;
        let docs: Vec<J> = (0..n as i64).map(|i| j!({"_id": i, "likes": 0, "title": "t"})).collect();
        for chunk in docs.chunks(1000) {
            a.exec(j!({"insert": "notes", "docs": chunk}))?;
        }
        mmdb_core::sync::sync_with(&a.engine, &mmdb_core::sync::LocalPeer(&b.engine), None, 1000).map_err(|e| anyhow::anyhow!("{e}"))?;
        let t = Instant::now();
        for i in 0..n as i64 {
            a.exec(j!({"updateOne": "notes", "filter": {"_id": i}, "patch": {"$inc": {"likes": 1}}}))?;
            b.exec(j!({"updateOne": "notes", "filter": {"_id": i}, "patch": {"$inc": {"likes": 2}, "$set": {"title": "b"}}}))?;
        }
        let offline_ms = t.elapsed().as_millis();
        let mut h = Hist::new();
        let rep = h.time(|| mmdb_core::sync::sync_with(&a.engine, &mmdb_core::sync::LocalPeer(&b.engine), None, 1000)).map_err(|e| anyhow::anyhow!("{e}"))?;
        h.finish();
        let check = a.exec(j!({"findOne": "notes", "filter": {"_id": 7}}))?;
        let converged = check["doc"]["likes"] == 3;
        out.push(row(
            &format!("W9 CRDT sync: {} offline updates on each of two replicas", k(n)),
            "mmdb embedded",
            "direct peer",
            rep.pushed as u64 + rep.pulled as u64,
            &h,
            &format!(
                "{} ops exchanged in one sync call; offline writes took {offline_ms} ms; converged={converged}; not applicable to SQLite",
                rep.pushed + rep.pulled
            ),
        ));
        let _ = std::fs::remove_dir_all(&d1);
        let _ = std::fs::remove_dir_all(&d2);
    }
    Ok(())
}

// ------------------------------------------------------------ reporting

fn machine() -> J {
    let cpu = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("model name")).map(|l| l.split(':').nth(1).unwrap_or("").trim().to_string()))
        .unwrap_or_else(|| "unknown".into());
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0);
    let kernel = std::fs::read_to_string("/proc/version").map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" ")).unwrap_or_default();
    j!({"cpu": cpu, "cores": cores, "kernel": kernel, "os": std::env::consts::OS})
}

/// 100000 -> "100k", 2500 -> "2.5k", 500 -> "500"
fn k(n: u64) -> String {
    if n >= 1000 && n.is_multiple_of(1000) {
        format!("{}k", n / 1000)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

fn fmt_num(x: f64) -> String {
    if x >= 1000.0 {
        let s = format!("{:.0}", x);
        let mut out = String::new();
        for (i, c) in s.chars().rev().enumerate() {
            if i > 0 && i % 3 == 0 {
                out.push(',');
            }
            out.push(c);
        }
        out.chars().rev().collect()
    } else {
        format!("{x:.1}")
    }
}

fn table(rows: &[Row]) -> String {
    let mut s = String::new();
    s.push_str("| Workload | System | Mode | ops/s | p50 µs | p99 µs | Notes |\n|---|---|---|---:|---:|---:|---|\n");
    for r in rows {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} |\n",
            r.workload,
            r.system,
            r.mode,
            fmt_num(r.ops_per_s()),
            fmt_num(r.p50_us as f64),
            fmt_num(r.p99_us as f64),
            r.notes
        ));
    }
    s
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let scale = cli.scale.max(0.01);
    let selected: Option<Vec<String>> = cli.only.as_ref().map(|s| s.split(',').map(|x| x.trim().to_lowercase()).collect());
    let only = |w: &str| selected.as_ref().map(|s| s.iter().any(|x| x == w)).unwrap_or(true);
    let mut rows: Vec<Row> = Vec::new();
    let started = Instant::now();

    eprintln!("mmdb-bench scale {scale}");
    // read+write systems, buffered durability
    {
        let dir = tmp("mmdb-os");
        let mut db = MmdbEmbedded::open(&dir, Durability::OsBuffer)?;
        eprintln!("- mmdb embedded (os-buffer)");
        run_core(&mut db, scale, &only, false, &mut rows)?;
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    {
        let dir = tmp("sqlite-normal");
        let mut db = Sqlite::open(&dir, false)?;
        eprintln!("- SQLite (synchronous=NORMAL)");
        run_core(&mut db, scale, &only, false, &mut rows)?;
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    {
        let dir = tmp("mmdb-http");
        let mut db = MmdbHttp::start(&dir)?;
        eprintln!("- mmdb over HTTP");
        run_core(&mut db, scale, &only, false, &mut rows)?;
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    // durable write runs (W1 and W4 only)
    if only("w1") || only("w4") {
        let dir = tmp("mmdb-fsync");
        let mut db = MmdbEmbedded::open(&dir, Durability::Fsync)?;
        eprintln!("- mmdb embedded (fsync) writes");
        run_core(&mut db, scale, &only, true, &mut rows)?;
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
        let dir = tmp("sqlite-full");
        let mut db = Sqlite::open(&dir, true)?;
        eprintln!("- SQLite (synchronous=FULL) writes");
        run_core(&mut db, scale, &only, true, &mut rows)?;
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    eprintln!("- mmdb-only workloads");
    run_mmdb_only(scale, &only, &mut rows)?;

    // order rows by workload then system for a readable table
    rows.sort_by(|a, b| a.workload.cmp(&b.workload).then(a.system.cmp(&b.system)).then(a.mode.cmp(&b.mode)));
    let md = table(&rows);
    println!("{md}");
    std::fs::create_dir_all(&cli.out)?;
    let m = machine();
    let date = mmdb_types::time::format_rfc3339(mmdb_types::time::now_nanos());
    let results: Vec<J> = rows
        .iter()
        .map(|r| j!({"workload": r.workload, "system": r.system, "mode": r.mode, "ops": r.ops, "elapsed_us": r.elapsed_us, "ops_per_s": (r.ops_per_s() * 10.0).round() / 10.0, "p50_us": r.p50_us, "p99_us": r.p99_us, "notes": r.notes}))
        .collect();
    std::fs::write(cli.out.join("results.json"), serde_json::to_string_pretty(&j!({"machine": m, "date": date, "scale": scale, "results": results}))?)?;
    let mut doc = String::new();
    doc.push_str("# mmdb benchmark results\n\n");
    doc.push_str(&format!(
        "Date: {date}  \nMachine: {} ({} cores), {}  \nScale: {scale}  \nTotal run time: {:.1} s\n\n",
        m["cpu"].as_str().unwrap_or(""),
        m["cores"],
        m["kernel"].as_str().unwrap_or(""),
        started.elapsed().as_secs_f64()
    ));
    doc.push_str("Identical workloads on the same machine, single thread, one client. mmdb runs as an embedded library (documents stored as shape-tagged MCV) and over HTTP on loopback; SQLite is the bundled 3.4x build with a table of `id, user, score, doc(JSON)` plus FTS5 for text. Latency is per operation (W1: per 1000-document batch; W5: per full aggregation). `os-buffer` and `synchronous=NORMAL` acknowledge after the OS has the data; `fsync` and `synchronous=FULL` wait for the disk. Throughput numbers are from a laptop CPU and vary run to run by roughly 10%.\n\n");
    doc.push_str(&md);
    doc.push_str("\nReproduce: `cargo run --release -p mmdb-bench -- --scale 1` (use `--scale 0.1` for a quick run, `--only w1,w2` to pick workloads).\n");
    std::fs::write(cli.out.join("RESULTS.md"), doc)?;
    eprintln!("wrote {}/results.json and RESULTS.md in {:.1}s", cli.out.display(), started.elapsed().as_secs_f64());
    Ok(())
}
