//! Role-based access control and document-level policies.
//!
//! Config (JSON):
//! ```json
//! {
//!   "tokens": { "<token>": { "roles": ["admin"] } },
//!   "roles": {
//!     "admin":  [ { "collections": "*", "ops": "*" } ],
//!     "reader": [ { "collections": ["users", "orders"], "ops": ["read"] } ],
//!     "tenant-a": [ { "collections": ["orders"], "ops": ["read", "write"], "filter": { "tenant": "a" } } ]
//!   }
//! }
//! ```
//! `ops` entries are request op names (`find`, `insert`, `aggregate`, ...),
//! the aliases `read` / `write`, or `*`. A rule with a `filter` is a
//! document-level policy: it is merged (`$and`) into the filter of every
//! find/count/aggregate/update/delete it authorises. Cross-collection
//! stages inside pipelines (`$lookup.from`, `$graphLookup.from`,
//! `$out`, `$merge.into`) are checked too; `$traverse` follows `$ref`
//! values whose target collections are only known at run time, so it is
//! authorised against the base collection only.

use std::collections::HashMap;

use mmdb_types::{json, Document, Value};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StarOrList {
    Star(String),
    List(Vec<String>),
}

impl StarOrList {
    fn matches(&self, item: &str) -> bool {
        match self {
            StarOrList::Star(s) => s == "*",
            StarOrList::List(l) => l.iter().any(|x| x == "*" || x == item),
        }
    }
    fn is_star(&self) -> bool {
        match self {
            StarOrList::Star(s) => s == "*",
            StarOrList::List(l) => l.iter().any(|x| x == "*"),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Rule {
    pub collections: StarOrList,
    pub ops: StarOrList,
    #[serde(default)]
    pub filter: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenEntry {
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AuthConfig {
    #[serde(default)]
    pub tokens: HashMap<String, TokenEntry>,
    #[serde(default)]
    pub roles: HashMap<String, Vec<Rule>>,
}

/// A resolved caller: the rules of all its roles.
#[derive(Debug, Clone, Default)]
pub struct Principal {
    pub roles: Vec<String>,
    pub rules: Vec<Rule>,
    /// Logged-in user name; `None` for auth-file tokens.
    pub user: Option<String>,
}

pub const READ_OPS: &[&str] = &[
    "find",
    "findOne",
    "count",
    "aggregate",
    "get",
    "scan",
    "shapes",
    "history",
    "diff",
    "changes",
    "live",
    "explain",
    "listIndexes",
    "listCollections",
    "stats",
    "ping",
    "embed",
    "recall",
];
pub const WRITE_OPS: &[&str] = &["insert", "update", "updateOne", "replace", "delete", "deleteOne", "put", "del", "remember", "forget"];
/// Administrative ops: need a rule that names them (or `*`) on `*` collections, or the `admin` role.
pub const ADMIN_OPS: &[&str] =
    &["createCollection", "dropCollection", "createIndex", "dropIndex", "live.create", "live.drop", "sync.push", "maintenance", "verify"];
const OPTION_KEYS: &[&str] = &["asOf", "isolation", "explain"];

impl AuthConfig {
    pub fn from_file(path: &std::path::Path) -> anyhow::Result<AuthConfig> {
        let s = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&s)?)
    }
    pub fn from_json(s: &str) -> anyhow::Result<AuthConfig> {
        Ok(serde_json::from_str(s)?)
    }
    pub fn resolve(&self, token: &str) -> Option<Principal> {
        let entry = self.tokens.get(token)?;
        let mut rules = Vec::new();
        for r in &entry.roles {
            if let Some(rs) = self.roles.get(r) {
                rules.extend(rs.iter().cloned());
            }
        }
        Some(Principal { roles: entry.roles.clone(), rules, user: None })
    }
}

fn op_matches(rule_ops: &StarOrList, op: &str) -> bool {
    if rule_ops.matches(op) {
        return true;
    }
    let alias = |name: &str, set: &[&str]| rule_ops.matches(name) && set.contains(&op);
    alias("read", READ_OPS) || alias("write", WRITE_OPS)
}

impl Principal {
    pub fn is_admin(&self) -> bool {
        self.roles.iter().any(|r| r == "admin") || self.rules.iter().any(|r| r.ops.is_star() && r.collections.is_star() && r.filter.is_none())
    }

    /// Rules granting `op` on `coll`.
    fn matching(&self, op: &str, coll: &str) -> Vec<&Rule> {
        self.rules.iter().filter(|r| op_matches(&r.ops, op) && r.collections.matches(coll)).collect()
    }

    /// Decide `op` on `coll`. `Ok(None)` = allowed without restriction,
    /// `Ok(Some(filter))` = allowed under a document policy, `Err` = denied.
    pub fn decide(&self, op: &str, coll: Option<&str>) -> Result<Option<Document>, String> {
        if self.is_admin() {
            return Ok(None);
        }
        let admin_op = ADMIN_OPS.contains(&op);
        match coll {
            Some(c) => {
                let rules = self.matching(op, c);
                if rules.is_empty() {
                    return Err(format!("{op} on collection '{c}' is not permitted"));
                }
                if admin_op && !rules.iter().any(|r| r.ops.matches(op) || r.ops.is_star()) {
                    return Err(format!("{op} requires an explicit grant"));
                }
                if rules.iter().any(|r| r.filter.is_none()) {
                    return Ok(None);
                }
                let filters: Vec<Value> = rules.iter().filter_map(|r| r.filter.as_ref()).filter_map(|f| json::from_json(f).ok()).collect();
                if filters.len() == 1 {
                    return Ok(filters[0].as_map().cloned());
                }
                let mut d = Document::new();
                d.insert("$or".into(), Value::Array(filters));
                Ok(Some(d))
            }
            None => {
                // collection-less ops need a grant on every collection
                let ok = self.rules.iter().any(|r| op_matches(&r.ops, op) && r.collections.is_star() && r.filter.is_none());
                if ok {
                    Ok(None)
                } else {
                    Err(format!("{op} is not permitted"))
                }
            }
        }
    }
}

/// Merge a policy filter into a request filter with `$and`.
pub fn merge_filter(existing: Option<&Value>, policy: &Document) -> Value {
    match existing {
        Some(Value::Map(m)) if !m.is_empty() => {
            Value::Map(Document::from([("$and".to_string(), Value::Array(vec![Value::Map(policy.clone()), Value::Map(m.clone())]))]))
        }
        _ => Value::Map(policy.clone()),
    }
}

/// Merge a policy into a pipeline: `$and` into a leading `$match`, else
/// prepend one.
pub fn merge_pipeline(stages: &[Value], policy: &Document) -> Vec<Value> {
    let mut out = Vec::with_capacity(stages.len() + 1);
    if let Some(Value::Map(first)) = stages.first() {
        if let Some(m) = first.get("$match") {
            out.push(Value::Map(Document::from([("$match".to_string(), merge_filter(Some(m), policy))])));
            out.extend(stages[1..].iter().cloned());
            return out;
        }
    }
    out.push(Value::Map(Document::from([("$match".to_string(), Value::Map(policy.clone()))])));
    out.extend(stages.iter().cloned());
    out
}

/// Every request op name the dispatcher understands (document keys are
/// sorted, so the op must be recognised rather than taken positionally).
pub const KNOWN_OPS: &[&str] = &[
    "transaction",
    "insert",
    "find",
    "findOne",
    "update",
    "updateOne",
    "replace",
    "delete",
    "deleteOne",
    "count",
    "aggregate",
    "get",
    "put",
    "del",
    "scan",
    "createCollection",
    "dropCollection",
    "listCollections",
    "createIndex",
    "dropIndex",
    "listIndexes",
    "shapes",
    "history",
    "diff",
    "changes",
    "live",
    "sync",
    "stats",
    "verify",
    "maintenance",
    "ping",
    "explain",
    "ask",
    "embed",
    "remember",
    "recall",
    "forget",
    "runEmbeddings",
];

/// Op name of a request document.
pub fn op_of(req: &Document) -> Option<&str> {
    if req.contains_key("transaction") {
        return Some("transaction");
    }
    if let Some(k) = KNOWN_OPS.iter().find(|k| **k != "explain" && req.contains_key(**k)) {
        return Some(k);
    }
    req.keys().map(|k| k.as_str()).find(|k| !OPTION_KEYS.contains(k))
}

/// Collections named by write-targets inside a pipeline, and read sources.
fn pipeline_targets(stages: &[Value]) -> (Vec<String>, Vec<String>) {
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    fn walk(stages: &[Value], reads: &mut Vec<String>, writes: &mut Vec<String>) {
        for s in stages {
            let Some(m) = s.as_map() else { continue };
            for (k, v) in m {
                match k.as_str() {
                    "$lookup" | "$graphLookup" => {
                        if let Some(f) = v.as_map().and_then(|x| x.get("from")).and_then(|f| f.as_str()) {
                            reads.push(f.to_string());
                        }
                        if let Some(Value::Array(sub)) = v.as_map().and_then(|x| x.get("pipeline")) {
                            walk(sub, reads, writes);
                        }
                    }
                    "$out" => {
                        if let Some(t) =
                            v.as_str().map(|s| s.to_string()).or_else(|| v.as_map().and_then(|x| x.get("coll")).and_then(|c| c.as_str()).map(|s| s.to_string()))
                        {
                            writes.push(t);
                        }
                    }
                    "$merge" => {
                        if let Some(t) = v.as_map().and_then(|x| x.get("into")).and_then(|c| c.as_str()) {
                            writes.push(t.to_string());
                        }
                    }
                    "$facet" => {
                        if let Some(fm) = v.as_map() {
                            for sub in fm.values() {
                                if let Some(a) = sub.as_array() {
                                    walk(a, reads, writes);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    walk(stages, &mut reads, &mut writes);
    (reads, writes)
}

/// Does a request name any collection in the reserved `_system` database?
/// Checks the op's collection, cross-collection pipeline targets and the
/// usual collection-bearing fields, recursively through transactions.
pub fn touches_system(m: &Document) -> bool {
    fn is_sys(s: &str) -> bool {
        s == "_system" || s.starts_with("_system.")
    }
    fn walk(v: &Value, key: Option<&str>) -> bool {
        match v {
            Value::Text(s) => {
                key.map(|k| (KNOWN_OPS.contains(&k) || matches!(k, "from" | "into" | "coll" | "collection" | "$out" | "db")) && is_sys(s)).unwrap_or(false)
            }
            Value::Array(a) => a.iter().any(|x| walk(x, key)),
            Value::Map(mm) => mm.iter().any(|(k, x)| walk(x, Some(k))),
            _ => false,
        }
    }
    walk(&Value::Map(m.clone()), None)
}

/// Authorise a request and return it rewritten with any document
/// policies applied. `Err(message)` means forbidden.
pub fn authorize(p: &Principal, req: &Value) -> Result<Value, String> {
    let Some(m) = req.as_map() else { return Err("request must be a document".into()) };
    if p.is_admin() {
        return Ok(req.clone());
    }
    let op = op_of(m).ok_or_else(|| "empty request".to_string())?;
    if touches_system(m) {
        return Err("the _system database is reserved for administrators".into());
    }
    let mut out = m.clone();
    match op {
        "transaction" => {
            let items = m.get("transaction").and_then(|t| t.as_array()).ok_or_else(|| "transaction must be an array".to_string())?;
            let mut rewritten = Vec::with_capacity(items.len());
            for it in items {
                rewritten.push(authorize(p, it)?);
            }
            out.insert("transaction".into(), Value::Array(rewritten));
            return Ok(Value::Map(out));
        }
        "live" => {
            let action = m.get("live").and_then(|v| v.as_str()).unwrap_or("");
            match action {
                "create" | "drop" => {
                    p.decide(&format!("live.{action}"), None)?;
                    if action == "create" {
                        if let Some(inner) = m.get("request") {
                            let r = authorize(p, inner)?;
                            out.insert("request".into(), r);
                        }
                    }
                }
                _ => {
                    p.decide("live", None)?;
                }
            }
            return Ok(Value::Map(out));
        }
        "sync" => {
            let action = m.get("sync").and_then(|v| v.as_str()).unwrap_or("");
            if action == "push" {
                p.decide("sync.push", None)?;
            } else {
                p.decide("sync", None)?;
            }
            return Ok(Value::Map(out));
        }
        "ask" => {
            // The model runs requests on the caller's behalf over the whole database:
            // readonly asks need a read grant on every collection, writing asks a write grant.
            let readonly = m.get("readonly").map(|v| v.truthy()).unwrap_or(true);
            p.decide("find", None).map_err(|_| "ask needs read access to every collection of the database".to_string())?;
            if !readonly {
                p.decide("insert", None).map_err(|_| "ask with readonly:false needs write access to every collection".to_string())?;
            }
            return Ok(Value::Map(out));
        }
        "embed" => return Ok(Value::Map(out)),
        "remember" | "recall" | "forget" => {
            // Agent memory lives in the `memories` collection of the database.
            if p.decide(op, Some("memories"))?.is_some() {
                return Err(format!("{op} is not permitted under a document policy"));
            }
            return Ok(Value::Map(out));
        }
        "runEmbeddings" => {
            p.decide("maintenance", None)?;
            return Ok(Value::Map(out));
        }
        "changes" => {
            let coll = m.get("collection").and_then(|c| c.as_str());
            if let Some(f) = p.decide("changes", coll)? {
                let _ = f; // change streams carry whole documents; a policy cannot be applied
                return Err("changes is not permitted under a document policy".into());
            }
            return Ok(Value::Map(out));
        }
        _ => {}
    }
    let coll = m.get(op).and_then(|v| v.as_str()).map(|s| s.to_string());
    let policy = p.decide(op, coll.as_deref())?;
    if op == "aggregate" {
        if let Some(Value::Array(stages)) = m.get("pipeline") {
            let (reads, writes) = pipeline_targets(stages);
            for r in reads {
                if p.decide("aggregate", Some(&r))?.is_some() {
                    return Err(format!("$lookup from '{r}' is not permitted under a document policy"));
                }
            }
            for w in writes {
                p.decide("insert", Some(&w))?;
                p.decide("delete", Some(&w))?;
            }
            if let Some(pol) = &policy {
                out.insert("pipeline".into(), Value::Array(merge_pipeline(stages, pol)));
            }
        }
        return Ok(Value::Map(out));
    }
    if let Some(pol) = policy {
        match op {
            "find" | "findOne" | "count" | "update" | "updateOne" | "delete" | "deleteOne" | "explain" => {
                let merged = merge_filter(m.get("filter"), &pol);
                out.insert("filter".into(), merged);
            }
            _ => return Err(format!("{op} is not permitted under a document policy")),
        }
    }
    Ok(Value::Map(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cfg() -> AuthConfig {
        AuthConfig::from_json(
            r#"{
          "tokens": {"root": {"roles": ["admin"]}, "r": {"roles": ["reader"]}, "ta": {"roles": ["tenant-a"]}, "ops": {"roles": ["operator"]}},
          "roles": {
            "admin": [{"collections": "*", "ops": "*"}],
            "reader": [{"collections": ["users", "orders"], "ops": ["read"]}],
            "tenant-a": [{"collections": ["orders"], "ops": ["read", "write"], "filter": {"tenant": "a"}}],
            "operator": [{"collections": "*", "ops": ["maintenance", "verify", "read"]}]
          }}"#,
        )
        .unwrap()
    }
    fn req(s: &str) -> Value {
        json::parse(s).unwrap()
    }
    #[test]
    fn decisions() {
        let c = cfg();
        let root = c.resolve("root").unwrap();
        assert!(root.is_admin());
        assert_eq!(authorize(&root, &req(r#"{"dropCollection":"x"}"#)).unwrap(), req(r#"{"dropCollection":"x"}"#));
        let r = c.resolve("r").unwrap();
        assert!(authorize(&r, &req(r#"{"find":"users","filter":{"a":1}}"#)).is_ok());
        assert!(authorize(&r, &req(r#"{"insert":"users","docs":[]}"#)).is_err());
        assert!(authorize(&r, &req(r#"{"find":"secrets"}"#)).is_err());
        assert!(authorize(&r, &req(r#"{"createIndex":"users","index":{}}"#)).is_err());
        assert!(
            authorize(&r, &req(r#"{"aggregate":"users","pipeline":[{"$lookup":{"from":"secrets","localField":"a","foreignField":"b","as":"x"}}]}"#)).is_err()
        );
        assert!(authorize(&r, &req(r#"{"aggregate":"users","pipeline":[{"$out":"users"}]}"#)).is_err());
        assert!(authorize(&r, &req(r#"{"transaction":[{"find":"users"},{"insert":"users","docs":[]}]}"#)).is_err());
        assert!(authorize(&r, &req(r#"{"listCollections":true}"#)).is_err(), "collection-less read needs a * grant");
        let ops = c.resolve("ops").unwrap();
        assert!(authorize(&ops, &req(r#"{"maintenance":true}"#)).is_ok());
        assert!(authorize(&ops, &req(r#"{"listCollections":true}"#)).is_ok());
        assert!(authorize(&ops, &req(r#"{"dropCollection":"x"}"#)).is_err());
        assert!(c.resolve("nope").is_none());
    }
    #[test]
    fn policy_merge() {
        let c = cfg();
        let ta = c.resolve("ta").unwrap();
        let out = authorize(&ta, &req(r#"{"find":"orders","filter":{"status":"paid"}}"#)).unwrap();
        assert_eq!(out, req(r#"{"find":"orders","filter":{"$and":[{"tenant":"a"},{"status":"paid"}]}}"#));
        let out = authorize(&ta, &req(r#"{"count":"orders"}"#)).unwrap();
        assert_eq!(out, req(r#"{"count":"orders","filter":{"tenant":"a"}}"#));
        let out = authorize(&ta, &req(r#"{"aggregate":"orders","pipeline":[{"$match":{"x":1}},{"$count":"n"}]}"#)).unwrap();
        assert_eq!(out, req(r#"{"aggregate":"orders","pipeline":[{"$match":{"$and":[{"tenant":"a"},{"x":1}]}},{"$count":"n"}]}"#));
        let out = authorize(&ta, &req(r#"{"aggregate":"orders","pipeline":[{"$count":"n"}]}"#)).unwrap();
        assert_eq!(out, req(r#"{"aggregate":"orders","pipeline":[{"$match":{"tenant":"a"}},{"$count":"n"}]}"#));
        let out = authorize(&ta, &req(r#"{"update":"orders","filter":{"_id":1},"patch":{"$set":{"a":1}}}"#)).unwrap();
        assert_eq!(out.as_map().unwrap().get("filter").unwrap(), &req(r#"{"$and":[{"tenant":"a"},{"_id":1}]}"#));
        // inserts cannot be policy-filtered
        assert!(authorize(&ta, &req(r#"{"insert":"orders","docs":[{"tenant":"b"}]}"#)).is_err());
        assert!(authorize(&ta, &req(r#"{"find":"users"}"#)).is_err());
    }
}
