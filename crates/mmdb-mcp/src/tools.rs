//! Tool catalogue and the mapping from tool arguments to mmdb requests.

use mmdb_core::EngineError;
use serde_json::{json as j, Map, Value as J};

use crate::McpServer;

#[derive(Clone, Debug)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: J,
    pub mutating: bool,
}

impl ToolDef {
    pub fn to_json(&self) -> J {
        j!({"name": self.name, "description": self.description, "inputSchema": self.input_schema, "annotations": {"readOnlyHint": !self.mutating, "destructiveHint": self.mutating && matches!(self.name, "delete" | "run_request")}})
    }
}

const MUTATING: &[&str] = &["insert", "update", "delete", "kv_put", "remember", "run_request"];

pub fn is_mutating(name: &str) -> bool {
    MUTATING.contains(&name)
}

fn obj(props: J, required: &[&str]) -> J {
    j!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

fn db_coll(extra: J) -> J {
    let mut props = Map::new();
    props.insert("db".into(), j!({"type": "string", "description": "Database name (default \"default\")"}));
    props.insert("collection".into(), j!({"type": "string", "description": "Collection name within the database"}));
    if let J::Object(m) = extra {
        for (k, v) in m {
            props.insert(k, v);
        }
    }
    J::Object(props)
}

/// All tools, or only the read-only ones.
pub fn tool_definitions(readonly: bool) -> Vec<ToolDef> {
    let all = vec![
        ToolDef { name: "list_databases", mutating: false, description: "List the databases in this mmdb server with their collection and document counts. Use it first to discover what data exists; the special `_system` database is hidden unless includeSystem is true.", input_schema: obj(j!({"includeSystem": {"type": "boolean"}}), &[]) },
        ToolDef { name: "list_collections", mutating: false, description: "List the collections of one database with their kind (documents, mergeable CRDT, time series, key-value), history window and options.", input_schema: obj(j!({"db": {"type": "string", "description": "Database name (default \"default\")"}}), &[]) },
        ToolDef { name: "describe_collection", mutating: false, description: "Describe a collection: the inferred shapes (every field path with its types and how many documents have it), the indexes, and the document count. Call this before writing filters or pipelines so you use real field names and indexed paths.", input_schema: db_coll(j!({})), },
        ToolDef { name: "find", mutating: false, description: "Find documents with an mmdb filter (MongoDB-style operators: $eq $ne $gt $gte $lt $lte $in $nin $exists $regex $all $elemMatch $size $and $or $not $text $near). Supports sort ({field: 1|-1}), projection ({field: 1} or {field: 0}), limit (default 50, max 500), skip, and asOf (RFC 3339 instant) to read the collection as it was at that time.", input_schema: db_coll(j!({"filter": {"type": "object"}, "sort": {"type": "object"}, "projection": {"type": "object"}, "limit": {"type": "integer", "minimum": 1, "maximum": 500}, "skip": {"type": "integer", "minimum": 0}, "asOf": {"type": "string", "description": "RFC 3339 timestamp for time travel"}})) },
        ToolDef { name: "aggregate", mutating: false, description: "Run an aggregation pipeline: an array of stages such as $match, $group (with $sum $avg $min $max $count $push $addToSet), $sort, $limit, $project, $unwind, $lookup, $facet, $bucket, $window.$timeBucket, $traverse (graph), $search (hybrid), $knn (vectors). A final $limit (default 200) is added when the pipeline has none.", input_schema: db_coll(j!({"pipeline": {"type": "array", "items": {"type": "object"}}, "limit": {"type": "integer", "minimum": 1, "maximum": 2000}})) },
        ToolDef { name: "count", mutating: false, description: "Count the documents matching a filter.", input_schema: db_coll(j!({"filter": {"type": "object"}})) },
        ToolDef { name: "search", mutating: false, description: "Ranked retrieval. Give text for full-text relevance (BM25), a vector plus its path for k-nearest-neighbour similarity, or both for hybrid search fused by reciprocal rank. Optional filter narrows candidates; k is the number of results (default 10).", input_schema: db_coll(j!({"text": {"type": "string"}, "textPaths": {"type": "array", "items": {"type": "string"}, "description": "Fields to search for text (default: all text fields)"}, "vector": {"type": "array", "items": {"type": "number"}}, "path": {"type": "string", "description": "Vector field path (required with vector)"}, "k": {"type": "integer", "minimum": 1, "maximum": 200}, "filter": {"type": "object"}})) },
        ToolDef { name: "insert", mutating: true, description: "Insert one or more documents. A document without _id gets a generated id. Returns the ids.", input_schema: db_coll(j!({"docs": {"type": "array", "items": {"type": "object"}, "minItems": 1}})) },
        ToolDef { name: "update", mutating: true, description: "Update documents matching filter with update operators in patch ($set $unset $inc $push $addToSet $pull $rename $min $max $currentDate) or a replacement document. multi defaults to true; upsert inserts when nothing matches.", input_schema: db_coll(j!({"filter": {"type": "object"}, "patch": {"type": "object"}, "upsert": {"type": "boolean"}, "multi": {"type": "boolean"}})) },
        ToolDef { name: "delete", mutating: true, description: "Delete documents matching filter (multi defaults to true). Deleted versions stay readable with asOf inside the collection's history window.", input_schema: db_coll(j!({"filter": {"type": "object"}, "multi": {"type": "boolean"}})) },
        ToolDef { name: "history", mutating: false, description: "List the stored versions of one document (newest first) with their commit times; useful to explain how a value changed.", input_schema: db_coll(j!({"id": {"description": "The document _id (string or number)"}, "limit": {"type": "integer", "minimum": 1, "maximum": 500}})) },
        ToolDef { name: "kv_get", mutating: false, description: "Read a value from a key-value collection.", input_schema: db_coll(j!({"key": {"type": "string"}})) },
        ToolDef { name: "kv_put", mutating: true, description: "Write a value into a key-value collection, optionally expiring after ttl (e.g. \"30m\").", input_schema: db_coll(j!({"key": {"type": "string"}, "value": {}, "ttl": {"type": "string"}})) },
        ToolDef { name: "kv_scan", mutating: false, description: "Scan keys of a key-value collection in order between from and to (exclusive), up to limit.", input_schema: db_coll(j!({"from": {"type": "string"}, "to": {"type": "string"}, "limit": {"type": "integer", "minimum": 1, "maximum": 1000}, "reverse": {"type": "boolean"}})) },
        ToolDef { name: "explain", mutating: false, description: "Explain how a find filter would run: which index or scan the planner chooses. Use it to check that a filter is efficient before running it on a large collection.", input_schema: db_coll(j!({"filter": {"type": "object"}})) },
        ToolDef { name: "recall", mutating: false, description: "Recall agent memories relevant to a query from this database's memory collection, ranked by similarity, text relevance and recency. Returns the best k memories with scores.", input_schema: obj(j!({"db": {"type": "string"}, "query": {"type": "string"}, "k": {"type": "integer", "minimum": 1, "maximum": 100}, "filter": {"type": "object"}}), &["query"]) },
        ToolDef { name: "remember", mutating: true, description: "Store a memory (free text plus optional metadata) in this database's memory collection so it can be recalled later by similarity and recency.", input_schema: obj(j!({"db": {"type": "string"}, "text": {"type": "string"}, "metadata": {"type": "object"}, "id": {"type": "string"}}), &["text"]) },
        ToolDef { name: "run_request", mutating: true, description: "Run a raw mmdb request document (any operation of the JSON request language, including DDL, transactions, live pipelines and sync). Prefer the specific tools; use this for operations they do not cover. Requires write access.", input_schema: obj(j!({"request": {"type": "object"}}), &["request"]) },
        ToolDef { name: "stats", mutating: false, description: "Engine statistics: storage, cache, collections, indexes, replication actor, AI providers.", input_schema: obj(j!({}), &[]) },
    ];
    if readonly {
        all.into_iter().filter(|t| !t.mutating).collect()
    } else {
        all
    }
}

fn str_arg<'a>(args: &'a J, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str())
}

fn db_of(args: &J) -> J {
    J::String(str_arg(args, "db").unwrap_or("default").to_string())
}

fn coll_of(args: &J) -> Result<String, EngineError> {
    str_arg(args, "collection").map(|s| s.to_string()).ok_or_else(|| EngineError::bad("argument 'collection' is required"))
}

fn limit_of(args: &J, default: u64, max: u64) -> u64 {
    args.get("limit").and_then(|l| l.as_u64()).unwrap_or(default).clamp(1, max)
}

/// Shapes, indexes and count of one collection, merged into one document.
pub fn describe(server: &McpServer, db: &str, coll: &str) -> Result<J, EngineError> {
    let shapes = server.run_request(&j!({"shapes": coll, "db": db}))?;
    let indexes =
        server.run_request(&j!({"listIndexes": coll, "db": db})).map(|v| v.get("indexes").cloned().unwrap_or(J::Array(vec![]))).unwrap_or(J::Array(vec![]));
    let count = server.run_request(&j!({"count": coll, "db": db})).map(|v| v.get("count").cloned().unwrap_or(J::Null)).unwrap_or(J::Null);
    let meta = server.run_request(&j!({"listCollections": true, "db": db})).ok().and_then(|v| {
        v.get("collections")?
            .as_array()?
            .iter()
            .find(|c| c.get("collection").and_then(|s| s.as_str()) == Some(coll) || c.get("name").and_then(|s| s.as_str()) == Some(coll))
            .cloned()
    });
    Ok(j!({
        "database": db,
        "collection": coll,
        "documents": count,
        "meta": meta,
        "indexes": indexes,
        "paths": shapes.get("paths").cloned().unwrap_or(J::Object(Default::default())),
        "shapes": shapes.get("shapes").cloned().unwrap_or(J::Array(vec![]))
    }))
}

/// Execute a tool by name.
pub fn run(server: &McpServer, name: &str, args: &J) -> Result<J, EngineError> {
    let db = db_of(args);
    match name {
        "list_databases" => {
            server.run_request(&j!({"listDatabases": true, "includeSystem": args.get("includeSystem").and_then(|b| b.as_bool()).unwrap_or(false)}))
        }
        "list_collections" => server.run_request(&j!({"listCollections": true, "db": db})),
        "describe_collection" => describe(server, db.as_str().unwrap_or("default"), &coll_of(args)?),
        "find" => {
            let mut req = j!({"find": coll_of(args)?, "db": db, "limit": limit_of(args, 50, 500)});
            for k in ["filter", "sort", "skip", "asOf"] {
                if let Some(v) = args.get(k) {
                    req[k] = v.clone();
                }
            }
            if let Some(p) = args.get("projection") {
                req["project"] = p.clone();
            }
            server.run_request(&req)
        }
        "aggregate" => {
            let mut pipeline =
                args.get("pipeline").and_then(|p| p.as_array()).cloned().ok_or_else(|| EngineError::bad("argument 'pipeline' must be an array of stages"))?;
            let has_limit = pipeline.iter().any(|s| s.get("$limit").is_some());
            if !has_limit {
                pipeline.push(j!({"$limit": limit_of(args, 200, 2000)}));
            }
            server.run_request(&j!({"aggregate": coll_of(args)?, "db": db, "pipeline": pipeline}))
        }
        "count" => server.run_request(&j!({"count": coll_of(args)?, "db": db, "filter": args.get("filter").cloned().unwrap_or(j!({}))})),
        "search" => {
            let coll = coll_of(args)?;
            let k = args.get("k").and_then(|v| v.as_u64()).unwrap_or(10).clamp(1, 200);
            let text = str_arg(args, "text");
            let vector = args.get("vector").and_then(|v| v.as_array()).cloned();
            let filter = args.get("filter").cloned();
            let stage = match (text, vector) {
                (None, None) => return Err(EngineError::bad("search needs text and/or vector")),
                (Some(t), None) => {
                    let mut s = j!({"$search": {"text": {"query": t}, "limit": k}});
                    if let Some(paths) = args.get("textPaths") {
                        s["$search"]["text"]["path"] = paths.clone();
                    }
                    if let Some(f) = &filter {
                        s["$search"]["filter"] = f.clone();
                    }
                    s
                }
                (None, Some(vec)) => {
                    let path = str_arg(args, "path").ok_or_else(|| EngineError::bad("search with a vector needs 'path'"))?;
                    let mut s = j!({"$knn": {"path": path, "query": vec, "k": k}});
                    if let Some(f) = &filter {
                        s["$knn"]["filter"] = f.clone();
                    }
                    s
                }
                (Some(t), Some(vec)) => {
                    let path = str_arg(args, "path").ok_or_else(|| EngineError::bad("search with a vector needs 'path'"))?;
                    let mut s = j!({"$search": {"text": {"query": t}, "vector": {"path": path, "query": vec, "k": k * 4}, "fusion": "rrf", "limit": k}});
                    if let Some(paths) = args.get("textPaths") {
                        s["$search"]["text"]["path"] = paths.clone();
                    }
                    if let Some(f) = &filter {
                        s["$search"]["filter"] = f.clone();
                    }
                    s
                }
            };
            server.run_request(&j!({"aggregate": coll, "db": db, "pipeline": [stage]}))
        }
        "insert" => {
            let docs = args.get("docs").cloned().ok_or_else(|| EngineError::bad("argument 'docs' is required"))?;
            server.run_request(&j!({"insert": coll_of(args)?, "db": db, "docs": docs}))
        }
        "update" => {
            let patch = args.get("patch").cloned().ok_or_else(|| EngineError::bad("argument 'patch' is required"))?;
            let mut req = j!({"update": coll_of(args)?, "db": db, "filter": args.get("filter").cloned().unwrap_or(j!({})), "patch": patch});
            for k in ["upsert", "multi"] {
                if let Some(v) = args.get(k) {
                    req[k] = v.clone();
                }
            }
            server.run_request(&req)
        }
        "delete" => {
            let filter =
                args.get("filter").cloned().ok_or_else(|| EngineError::bad("argument 'filter' is required (use {} to delete everything on purpose)"))?;
            let mut req = j!({"delete": coll_of(args)?, "db": db, "filter": filter});
            if let Some(m) = args.get("multi") {
                req["multi"] = m.clone();
            }
            server.run_request(&req)
        }
        "history" => {
            let id = args.get("id").cloned().ok_or_else(|| EngineError::bad("argument 'id' is required"))?;
            server.run_request(&j!({"history": coll_of(args)?, "db": db, "id": id, "limit": limit_of(args, 50, 500)}))
        }
        "kv_get" => server
            .run_request(&j!({"get": coll_of(args)?, "db": db, "key": str_arg(args, "key").ok_or_else(|| EngineError::bad("argument 'key' is required"))?})),
        "kv_put" => {
            let mut req = j!({"put": coll_of(args)?, "db": db, "key": str_arg(args, "key").ok_or_else(|| EngineError::bad("argument 'key' is required"))?, "value": args.get("value").cloned().unwrap_or(J::Null)});
            if let Some(t) = args.get("ttl") {
                req["ttl"] = t.clone();
            }
            server.run_request(&req)
        }
        "kv_scan" => {
            let mut req = j!({"scan": coll_of(args)?, "db": db, "limit": limit_of(args, 100, 1000)});
            for k in ["from", "to", "reverse"] {
                if let Some(v) = args.get(k) {
                    req[k] = v.clone();
                }
            }
            server.run_request(&req)
        }
        "explain" => server.run_request(&j!({"explain": true, "find": coll_of(args)?, "db": db, "filter": args.get("filter").cloned().unwrap_or(j!({}))})),
        "recall" => {
            let mut body = j!({"query": str_arg(args, "query").ok_or_else(|| EngineError::bad("argument 'query' is required"))?});
            for k in ["k", "filter"] {
                if let Some(v) = args.get(k) {
                    body[k] = v.clone();
                }
            }
            server.run_request(&j!({"recall": body, "db": db}))
        }
        "remember" => {
            let mut body = j!({"text": str_arg(args, "text").ok_or_else(|| EngineError::bad("argument 'text' is required"))?});
            for k in ["metadata", "id"] {
                if let Some(v) = args.get(k) {
                    body[k] = v.clone();
                }
            }
            server.run_request(&j!({"remember": body, "db": db}))
        }
        "run_request" => {
            let req = args.get("request").cloned().ok_or_else(|| EngineError::bad("argument 'request' is required"))?;
            if !req.is_object() {
                return Err(EngineError::bad("'request' must be a JSON object"));
            }
            server.run_request(&req)
        }
        "stats" => server.run_request(&j!({"stats": true})),
        other => Err(EngineError::bad(format!("unknown tool {other}"))),
    }
}
