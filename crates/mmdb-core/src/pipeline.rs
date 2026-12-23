//! The aggregation pipeline executor. A pipeline is an array of stage
//! documents; each stage maps a list of documents to a list of documents.
//! Stages are executed in order over materialised batches. A `$match`,
//! `$search`, `$knn` or `$geoNear` that opens a pipeline on a collection
//! uses the engine's planner and indexes instead of a full scan.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use mmdb_types::value::compare;
use mmdb_types::{json, time, Document, Path, Value};

use crate::catalog::CollectionMeta;
use crate::engine::{apply_projection, sort_docs, Engine, FindOpts};
use crate::error::{EngineError, Result};
use crate::expr::{self, eval, Vars};
use crate::filter::{self, geo_of, near_args};
use crate::text::TextQuery;
use crate::txn::Txn;

pub enum Source<'a> {
    Collection(&'a CollectionMeta),
    Docs(Vec<Document>),
}

/// Input to a stage: either the whole base collection (not yet read) or a
/// materialised batch.
#[allow(clippy::large_enum_variant)]
enum Input {
    Collection(CollectionMeta),
    Docs(Vec<Document>),
}

impl Input {
    fn materialize(self, engine: &Engine, txn: &mut Txn) -> Result<Vec<Document>> {
        match self {
            Input::Docs(d) => Ok(d),
            Input::Collection(c) => engine.find_docs(txn, &c, &Document::new(), &FindOpts::default()),
        }
    }
}

pub fn run(engine: &Engine, txn: &mut Txn, source: Source<'_>, stages: &[Value], vars: &Vars) -> Result<Vec<Document>> {
    let (mut input, base) = match source {
        Source::Collection(c) => (Input::Collection(c.clone()), Some(c.clone())),
        Source::Docs(d) => (Input::Docs(d), None),
    };
    for stage in stages {
        let m = stage.as_map().ok_or_else(|| EngineError::bad("pipeline stage must be a document"))?;
        if m.len() != 1 {
            return Err(EngineError::bad(format!("pipeline stage must have exactly one key, got {}", m.len())));
        }
        let (name, arg) = m.iter().next().unwrap();
        let out = apply_stage(engine, txn, base.as_ref(), input, name, arg, vars)?;
        input = Input::Docs(out);
    }
    input.materialize(engine, txn)
}

/// Stage names with a one-line note, for `explain`.
pub fn explain(stages: &[Value]) -> Value {
    let mut out = Vec::new();
    for s in stages {
        if let Some(m) = s.as_map() {
            for (k, v) in m {
                let note = match k.as_str() {
                    "$match" => "filter; uses indexes when it opens the pipeline".to_string(),
                    "$search" => "hybrid retrieval with rank fusion".into(),
                    "$knn" | "$vectorSearch" => "vector k-NN (HNSW when indexed)".into(),
                    "$traverse" | "$graphLookup" => "graph expansion over refs / adjacency".into(),
                    "$lookup" => "join to another collection".into(),
                    "$group" | "$bucket" | "$sortByCount" => "aggregation".into(),
                    "$window" => "windowed computation".into(),
                    "$downsample" => "time-bucket statistics".into(),
                    "$out" | "$merge" => "writes results".into(),
                    _ => format!("{} argument", v.type_tag().name()),
                };
                let mut d = Document::new();
                d.insert("stage".into(), Value::Text(k.clone()));
                d.insert("note".into(), Value::Text(note));
                out.push(Value::Map(d));
            }
        }
    }
    Value::Array(out)
}

fn apply_stage(engine: &Engine, txn: &mut Txn, base: Option<&CollectionMeta>, input: Input, name: &str, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    match name {
        "$match" => {
            let f = arg.as_map().ok_or_else(|| EngineError::bad("$match needs a document"))?;
            match input {
                Input::Collection(c) => engine.find_docs(txn, &c, f, &FindOpts::default()),
                Input::Docs(docs) => {
                    let mut out = Vec::with_capacity(docs.len());
                    for d in docs {
                        let v = Value::Map(d);
                        if filter::matches(f, &v)? {
                            if let Value::Map(d) = v {
                                out.push(d);
                            }
                        }
                    }
                    Ok(out)
                }
            }
        }
        "$search" => stage_search(engine, txn, base, input, arg, vars),
        "$knn" | "$vectorSearch" => stage_knn(engine, txn, base, input, arg, vars),
        "$geoNear" => stage_geo_near(engine, txn, input, arg, vars),
        "$documents" => {
            let a = arg.as_array().ok_or_else(|| EngineError::bad("$documents needs an array"))?;
            let mut out = Vec::new();
            for d in a {
                match eval(d, &Value::Null, vars)? {
                    Value::Map(m) => out.push(m),
                    _ => return Err(EngineError::bad("$documents items must be documents")),
                }
            }
            Ok(out)
        }
        _ => {
            let docs = input.materialize(engine, txn)?;
            apply_memory_stage(engine, txn, base, docs, name, arg, vars)
        }
    }
}

fn apply_memory_stage(
    engine: &Engine,
    txn: &mut Txn,
    base: Option<&CollectionMeta>,
    docs: Vec<Document>,
    name: &str,
    arg: &Value,
    vars: &Vars,
) -> Result<Vec<Document>> {
    match name {
        "$project" => {
            let p = arg.as_map().ok_or_else(|| EngineError::bad("$project needs a document"))?;
            docs.iter().map(|d| apply_projection(d, p)).collect()
        }
        "$addFields" | "$set" => {
            let fields = arg.as_map().ok_or_else(|| EngineError::bad(format!("{name} needs a document")))?;
            let mut out = Vec::with_capacity(docs.len());
            for d in docs {
                let mut root = Value::Map(d);
                let snapshot = root.clone();
                for (k, e) in fields {
                    let v = eval(e, &snapshot, vars)?;
                    Path::parse(k)?.set(&mut root, v)?;
                }
                out.push(as_doc(root));
            }
            Ok(out)
        }
        "$unset" => {
            let paths: Vec<Path> = match arg {
                Value::Text(s) => vec![Path::parse(s)?],
                Value::Array(a) => a
                    .iter()
                    .map(|p| Ok(Path::parse(p.as_str().ok_or_else(|| EngineError::bad("$unset paths must be strings"))?)?))
                    .collect::<Result<Vec<Path>>>()?,
                _ => return Err(EngineError::bad("$unset needs a string or array")),
            };
            let mut out = Vec::with_capacity(docs.len());
            for d in docs {
                let mut root = Value::Map(d);
                for p in &paths {
                    p.remove(&mut root);
                }
                out.push(as_doc(root));
            }
            Ok(out)
        }
        "$replaceRoot" | "$replaceWith" => {
            let e = if name == "$replaceRoot" {
                arg.as_map().and_then(|m| m.get("newRoot")).ok_or_else(|| EngineError::bad("$replaceRoot needs newRoot"))?
            } else {
                arg
            };
            let mut out = Vec::with_capacity(docs.len());
            for d in docs {
                match eval(e, &Value::Map(d), vars)? {
                    Value::Map(m) => out.push(m),
                    other => return Err(EngineError::bad(format!("{name}: new root must be a document, got {}", other.type_tag().name()))),
                }
            }
            Ok(out)
        }
        "$unwind" => stage_unwind(docs, arg),
        "$group" => stage_group(docs, arg, vars),
        "$sort" => {
            let s = arg.as_map().ok_or_else(|| EngineError::bad("$sort needs a document"))?;
            let mut docs = docs;
            sort_docs(&mut docs, s)?;
            Ok(docs)
        }
        "$limit" => {
            let n = arg.as_i64().ok_or_else(|| EngineError::bad("$limit needs a number"))?.max(0) as usize;
            Ok(docs.into_iter().take(n).collect())
        }
        "$skip" => {
            let n = arg.as_i64().ok_or_else(|| EngineError::bad("$skip needs a number"))?.max(0) as usize;
            Ok(docs.into_iter().skip(n).collect())
        }
        "$sample" => {
            let n = arg.as_map().and_then(|m| m.get("size")).and_then(|s| s.as_i64()).ok_or_else(|| EngineError::bad("$sample needs {size}"))?.max(0) as usize;
            let mut docs = docs;
            // partial Fisher-Yates
            let len = docs.len();
            for i in 0..n.min(len) {
                let j = i + ((crate::hnsw::rand_unit() * (len - i) as f64) as usize).min(len - i - 1);
                docs.swap(i, j);
            }
            docs.truncate(n);
            Ok(docs)
        }
        "$count" => {
            let field = arg.as_str().ok_or_else(|| EngineError::bad("$count needs a field name"))?;
            let mut d = Document::new();
            d.insert(field.to_string(), Value::Int(docs.len() as i64));
            Ok(vec![d])
        }
        "$lookup" => stage_lookup(engine, txn, docs, arg, vars),
        "$traverse" => stage_traverse(engine, txn, base, docs, arg, vars),
        "$graphLookup" => stage_graph_lookup(engine, txn, docs, arg, vars),
        "$window" => stage_window(docs, arg, vars),
        "$downsample" => stage_downsample(docs, arg, vars),
        "$bucket" => stage_bucket(docs, arg, vars),
        "$sortByCount" => {
            let mut counts: BTreeMap<Value, i64> = BTreeMap::new();
            for d in &docs {
                let k = eval(arg, &Value::Map(d.clone()), vars)?;
                *counts.entry(k).or_default() += 1;
            }
            let mut out: Vec<Document> = counts
                .into_iter()
                .map(|(k, n)| {
                    let mut d = Document::new();
                    d.insert("_id".into(), k);
                    d.insert("count".into(), Value::Int(n));
                    d
                })
                .collect();
            out.sort_by(|a, b| compare(b.get("count").unwrap(), a.get("count").unwrap()).then_with(|| compare(a.get("_id").unwrap(), b.get("_id").unwrap())));
            Ok(out)
        }
        "$facet" => {
            let facets = arg.as_map().ok_or_else(|| EngineError::bad("$facet needs a document"))?;
            let mut out = Document::new();
            for (fname, stages) in facets {
                let stages = stages.as_array().ok_or_else(|| EngineError::bad("$facet values must be arrays of stages"))?;
                let res = run(engine, txn, Source::Docs(docs.clone()), stages, vars)?;
                out.insert(fname.clone(), Value::Array(res.into_iter().map(Value::Map).collect()));
            }
            Ok(vec![out])
        }
        "$validate" => {
            let schema = arg.as_map().and_then(|m| m.get("schema")).unwrap_or(arg);
            let schema = json::to_json(schema);
            let mut out = Vec::with_capacity(docs.len());
            for mut d in docs {
                let errs = crate::schema::validate(&schema, &Value::Map(d.clone()));
                d.insert("_valid".into(), Value::Bool(errs.is_empty()));
                d.insert("_errors".into(), Value::Array(errs.into_iter().map(Value::Text).collect()));
                out.push(d);
            }
            Ok(out)
        }
        "$graphStats" => {
            let m = arg.as_map().cloned().unwrap_or_default();
            let via = m.get("via").and_then(|v| v.as_str()).unwrap_or("*").to_string();
            let as_field = m.get("as").and_then(|v| v.as_str()).unwrap_or("_degree").to_string();
            let mut out = Vec::with_capacity(docs.len());
            for mut d in docs {
                let refs = crate::index::refs_in(&Value::Map(d.clone()));
                let n = refs.iter().filter(|(p, _)| via == "*" || *p == via).count();
                d.insert(as_field.clone(), Value::Int(n as i64));
                out.push(d);
            }
            Ok(out)
        }
        "$out" => {
            let target = match arg {
                Value::Text(s) => s.clone(),
                Value::Map(m) => m
                    .get("coll")
                    .or_else(|| m.get("into"))
                    .and_then(|c| c.as_str())
                    .ok_or_else(|| EngineError::bad("$out needs a collection name"))?
                    .to_string(),
                _ => return Err(EngineError::bad("$out needs a collection name")),
            };
            let coll = engine.ensure_collection(&target)?;
            engine.delete_docs(txn, &coll, &Document::new(), true)?;
            for d in &docs {
                engine.insert_doc(txn, &coll, d.clone())?;
            }
            Ok(docs)
        }
        "$merge" => stage_merge(engine, txn, docs, arg),
        "$fn" => {
            // {$fn: "name"} or {$fn: {name, input: expr (default $$ROOT), as: field}}
            let (name, input_expr, as_field) = match arg {
                Value::Text(n) => (n.clone(), None, None),
                Value::Map(m) => (
                    m.get("name").and_then(|n| n.as_str()).ok_or_else(|| EngineError::bad("$fn needs name"))?.to_string(),
                    m.get("input").cloned(),
                    m.get("as").and_then(|a| a.as_str()).map(|s| s.to_string()),
                ),
                _ => return Err(EngineError::bad("$fn form")),
            };
            let mut out = Vec::with_capacity(docs.len());
            for d in docs {
                let root = Value::Map(d.clone());
                let input = match &input_expr {
                    Some(e) => crate::expr::eval(e, &root, vars)?,
                    None => root.clone(),
                };
                let r = engine.call_function(&name, &input)?;
                match (&as_field, r) {
                    (Some(f), v) => {
                        let mut root = root;
                        mmdb_types::Path::parse(f)?.set(&mut root, v)?;
                        out.push(root.as_map().cloned().unwrap_or_default());
                    }
                    (None, Value::Null) => {}
                    (None, Value::Map(m)) => out.push(m),
                    (None, other) => {
                        return Err(EngineError::bad(format!(
                            "$fn {name}: output must be a document or null when no 'as' is given, got {}",
                            other.type_tag().name()
                        )))
                    }
                }
            }
            Ok(out)
        }
        other => Err(EngineError::Unsupported(format!("pipeline stage {other}"))),
    }
}

fn as_doc(v: Value) -> Document {
    match v {
        Value::Map(m) => m,
        other => {
            let mut d = Document::new();
            d.insert("value".into(), other);
            d
        }
    }
}

fn doc_key(v: &Value) -> String {
    json::to_string(v)
}

// ------------------------------------------------------------------ unwind

fn stage_unwind(docs: Vec<Document>, arg: &Value) -> Result<Vec<Document>> {
    let (path_s, preserve, index_field) = match arg {
        Value::Text(s) => (s.as_str(), false, None),
        Value::Map(m) => (
            m.get("path").and_then(|p| p.as_str()).ok_or_else(|| EngineError::bad("$unwind needs path"))?,
            m.get("preserveNullAndEmptyArrays").map(|v| v.truthy()).unwrap_or(false),
            m.get("includeArrayIndex").and_then(|v| v.as_str()),
        ),
        _ => return Err(EngineError::bad("$unwind needs a path")),
    };
    let path = Path::parse(path_s.strip_prefix('$').unwrap_or(path_s))?;
    let mut out = Vec::new();
    for d in docs {
        let root = Value::Map(d);
        match path.get(&root).cloned() {
            Some(Value::Array(a)) if !a.is_empty() => {
                for (i, el) in a.into_iter().enumerate() {
                    let mut r = root.clone();
                    path.set(&mut r, el)?;
                    if let Some(f) = index_field {
                        Path::parse(f)?.set(&mut r, Value::Int(i as i64))?;
                    }
                    out.push(as_doc(r));
                }
            }
            Some(Value::Array(_)) | None | Some(Value::Null) => {
                if preserve {
                    let mut r = root;
                    path.remove(&mut r);
                    if let Some(f) = index_field {
                        Path::parse(f)?.set(&mut r, Value::Null)?;
                    }
                    out.push(as_doc(r));
                }
            }
            Some(_) => {
                let mut r = root;
                if let Some(f) = index_field {
                    Path::parse(f)?.set(&mut r, Value::Null)?;
                }
                out.push(as_doc(r));
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ group

/// An accumulator specification: `{"$sum": expr}` etc.
struct AccSpec {
    op: String,
    arg: Value,
}

fn parse_acc(spec: &Value) -> Result<AccSpec> {
    let m = spec.as_map().ok_or_else(|| EngineError::bad("accumulator must be a document like {$sum: expr}"))?;
    if m.len() != 1 {
        return Err(EngineError::bad("accumulator must have exactly one operator"));
    }
    let (op, arg) = m.iter().next().unwrap();
    if !op.starts_with('$') {
        return Err(EngineError::bad(format!("unknown accumulator {op}")));
    }
    Ok(AccSpec { op: op.clone(), arg: arg.clone() })
}

/// Evaluate the accumulator's input for one document. `$count` takes no input.
fn acc_input(spec: &AccSpec, doc: &Value, vars: &Vars) -> Result<Value> {
    match spec.op.as_str() {
        "$count" => Ok(Value::Int(1)),
        "$percentile" => {
            let m = spec.arg.as_map().ok_or_else(|| EngineError::bad("$percentile needs {input, p}"))?;
            eval(m.get("input").ok_or_else(|| EngineError::bad("$percentile.input"))?, doc, vars)
        }
        _ => eval(&spec.arg, doc, vars),
    }
}

fn finalize_acc(spec: &AccSpec, values: Vec<Value>) -> Result<Value> {
    let nums = |vals: &[Value]| -> Vec<f64> { vals.iter().filter_map(|v| v.as_f64()).collect() };
    Ok(match spec.op.as_str() {
        "$sum" | "$count" => {
            let all_int = values.iter().filter(|v| v.is_numeric()).all(|v| matches!(v, Value::Int(_)));
            let s: f64 = nums(&values).iter().sum();
            if all_int && s.fract() == 0.0 && s.abs() < 9e18 {
                Value::Int(s as i64)
            } else {
                Value::Float(s)
            }
        }
        "$avg" => {
            let n = nums(&values);
            if n.is_empty() {
                Value::Null
            } else {
                Value::Float(n.iter().sum::<f64>() / n.len() as f64)
            }
        }
        "$min" => values.into_iter().filter(|v| !v.is_null()).min_by(compare).unwrap_or(Value::Null),
        "$max" => values.into_iter().filter(|v| !v.is_null()).max_by(compare).unwrap_or(Value::Null),
        "$first" => values.into_iter().next().unwrap_or(Value::Null),
        "$last" => values.into_iter().last().unwrap_or(Value::Null),
        "$push" => Value::Array(values),
        "$addToSet" => {
            let mut set: Vec<Value> = Vec::new();
            for v in values {
                if !set.iter().any(|e| compare(e, &v) == std::cmp::Ordering::Equal) {
                    set.push(v);
                }
            }
            Value::Array(set)
        }
        "$distinct" => {
            let set: BTreeSet<Value> = values.into_iter().collect();
            Value::Int(set.len() as i64)
        }
        "$stdDevPop" | "$stdDevSamp" => {
            let n = nums(&values);
            let cnt = n.len() as f64;
            let denom = if spec.op == "$stdDevPop" { cnt } else { cnt - 1.0 };
            if n.is_empty() || denom <= 0.0 {
                Value::Null
            } else {
                let mean = n.iter().sum::<f64>() / cnt;
                let var = n.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / denom;
                Value::Float(var.sqrt())
            }
        }
        "$median" => {
            let mut n = nums(&values);
            if n.is_empty() {
                Value::Null
            } else {
                n.sort_by(|a, b| a.total_cmp(b));
                Value::Float(percentile_of(&n, 0.5))
            }
        }
        "$percentile" => {
            let m = spec.arg.as_map().ok_or_else(|| EngineError::bad("$percentile needs {input, p}"))?;
            let ps: Vec<f64> = match m.get("p") {
                Some(Value::Array(a)) => a.iter().filter_map(|p| p.as_f64()).collect(),
                Some(p) => p.as_f64().into_iter().collect(),
                None => vec![0.5],
            };
            let mut n = nums(&values);
            n.sort_by(|a, b| a.total_cmp(b));
            if n.is_empty() {
                Value::Array(ps.iter().map(|_| Value::Null).collect())
            } else {
                Value::Array(ps.iter().map(|p| Value::Float(percentile_of(&n, *p))).collect())
            }
        }
        "$mergeObjects" => {
            let mut out = Document::new();
            for v in values {
                if let Value::Map(m) = v {
                    out.extend(m);
                }
            }
            Value::Map(out)
        }
        other => return Err(EngineError::Unsupported(format!("accumulator {other}"))),
    })
}

fn percentile_of(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let rank = (p.clamp(0.0, 1.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

/// Parse `{field: accumulator}` pairs, skipping `skip_key`.
fn parse_acc_fields(spec: &Document, skip_key: &str) -> Result<Vec<(String, AccSpec)>> {
    let mut out = Vec::new();
    for (k, v) in spec {
        if k == skip_key {
            continue;
        }
        out.push((k.clone(), parse_acc(v)?));
    }
    Ok(out)
}

/// Group documents by `key_of(doc)`, accumulate `accs`, and build one output
/// document per group with `_id` set from `id_of(key)`.
fn group_by<F>(docs: &[Document], accs: &[(String, AccSpec)], vars: &Vars, key_of: F) -> Result<Vec<(Value, Vec<Vec<Value>>)>>
where
    F: Fn(&Value) -> Result<Value>,
{
    let mut order: Vec<Value> = Vec::new();
    let mut groups: HashMap<String, (Value, Vec<Vec<Value>>)> = HashMap::new();
    for d in docs {
        let root = Value::Map(d.clone());
        let key = key_of(&root)?;
        let ks = doc_key(&key);
        let entry = groups.entry(ks).or_insert_with(|| {
            order.push(key.clone());
            (key.clone(), vec![Vec::new(); accs.len()])
        });
        for (i, (_, spec)) in accs.iter().enumerate() {
            let v = acc_input(spec, &root, vars)?;
            if matches!(spec.op.as_str(), "$sum" | "$avg" | "$min" | "$max" | "$stdDevPop" | "$stdDevSamp" | "$median" | "$percentile") && v.is_null() {
                continue;
            }
            entry.1[i].push(v);
        }
    }
    let mut out = Vec::with_capacity(order.len());
    for k in order {
        if let Some(g) = groups.remove(&doc_key(&k)) {
            out.push(g);
        }
    }
    Ok(out)
}

fn stage_group(docs: Vec<Document>, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    let spec = arg.as_map().ok_or_else(|| EngineError::bad("$group needs a document"))?;
    let id_expr = spec.get("_id").cloned().unwrap_or(Value::Null);
    let accs = parse_acc_fields(spec, "_id")?;
    let groups = group_by(&docs, &accs, vars, |root| eval(&id_expr, root, vars))?;
    let mut out = Vec::with_capacity(groups.len());
    for (key, cols) in groups {
        let mut d = Document::new();
        d.insert("_id".into(), key);
        for ((name, spec), vals) in accs.iter().zip(cols) {
            d.insert(name.clone(), finalize_acc(spec, vals)?);
        }
        out.push(d);
    }
    Ok(out)
}

// ------------------------------------------------------------------ bucket

fn stage_bucket(docs: Vec<Document>, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    let m = arg.as_map().ok_or_else(|| EngineError::bad("$bucket needs a document"))?;
    let group_by_e = m.get("groupBy").ok_or_else(|| EngineError::bad("$bucket needs groupBy"))?;
    let bounds = m.get("boundaries").and_then(|b| b.as_array()).ok_or_else(|| EngineError::bad("$bucket needs boundaries"))?;
    if bounds.len() < 2 {
        return Err(EngineError::bad("$bucket needs at least two boundaries"));
    }
    let default = m.get("default").cloned();
    let output = m.get("output").and_then(|o| o.as_map()).cloned().unwrap_or_else(|| {
        let mut d = Document::new();
        d.insert("count".into(), Value::Map(Document::from([("$sum".to_string(), Value::Int(1))])));
        d
    });
    let accs = parse_acc_fields(&output, "")?;
    let groups = group_by(&docs, &accs, vars, |root| {
        let v = eval(group_by_e, root, vars)?;
        for w in bounds.windows(2) {
            if compare(&v, &w[0]) != std::cmp::Ordering::Less && compare(&v, &w[1]) == std::cmp::Ordering::Less {
                return Ok(w[0].clone());
            }
        }
        default.clone().ok_or_else(|| EngineError::bad(format!("$bucket: value {} falls outside boundaries and no default is set", json::to_string(&v))))
    })?;
    let mut out = Vec::with_capacity(groups.len());
    for (key, cols) in groups {
        let mut d = Document::new();
        d.insert("_id".into(), key);
        for ((name, spec), vals) in accs.iter().zip(cols) {
            d.insert(name.clone(), finalize_acc(spec, vals)?);
        }
        out.push(d);
    }
    out.sort_by(|a, b| compare(a.get("_id").unwrap(), b.get("_id").unwrap()));
    Ok(out)
}

// ------------------------------------------------------------------ lookup

fn stage_lookup(engine: &Engine, txn: &mut Txn, docs: Vec<Document>, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    let m = arg.as_map().ok_or_else(|| EngineError::bad("$lookup needs a document"))?;
    let from = m.get("from").and_then(|f| f.as_str()).ok_or_else(|| EngineError::bad("$lookup needs from"))?;
    let as_field = m.get("as").and_then(|f| f.as_str()).ok_or_else(|| EngineError::bad("$lookup needs as"))?;
    let as_path = Path::parse(as_field)?;
    let foreign = engine.resolve_collection(from)?;

    if let Some(pipeline) = m.get("pipeline") {
        let stages = pipeline.as_array().ok_or_else(|| EngineError::bad("$lookup.pipeline must be an array"))?;
        let lets = m.get("let").and_then(|l| l.as_map()).cloned().unwrap_or_default();
        let mut out = Vec::with_capacity(docs.len());
        for d in docs {
            let root = Value::Map(d);
            let mut v2 = vars.clone();
            for (k, e) in &lets {
                v2.insert(k.clone(), eval(e, &root, vars)?);
            }
            let stages: Vec<Value> =
                if let (Some(lf), Some(ff)) = (m.get("localField").and_then(|f| f.as_str()), m.get("foreignField").and_then(|f| f.as_str())) {
                    // combined form: equality match first, then the pipeline
                    let mut vals = Vec::new();
                    Path::parse(lf)?.get_all(&root, &mut vals);
                    let targets: Vec<Value> = vals.into_iter().flat_map(flatten_one).collect();
                    let mut pre = Document::new();
                    pre.insert(ff.to_string(), Value::Map(Document::from([("$in".to_string(), Value::Array(targets))])));
                    let mut s = vec![Value::Map(Document::from([("$match".to_string(), Value::Map(pre))]))];
                    s.extend(stages.iter().cloned());
                    s
                } else {
                    stages.to_vec()
                };
            let joined = run(engine, txn, Source::Collection(&foreign), &stages, &v2)?;
            let mut r = root;
            as_path.set(&mut r, Value::Array(joined.into_iter().map(Value::Map).collect()))?;
            out.push(as_doc(r));
        }
        return Ok(out);
    }

    let local = m.get("localField").and_then(|f| f.as_str()).ok_or_else(|| EngineError::bad("$lookup needs localField or pipeline"))?;
    let foreign_field = m.get("foreignField").and_then(|f| f.as_str()).ok_or_else(|| EngineError::bad("$lookup needs foreignField"))?;
    let local_path = Path::parse(local)?;
    let foreign_path = Path::parse(foreign_field)?;

    // collect distinct local values
    let mut per_doc: Vec<Vec<Value>> = Vec::with_capacity(docs.len());
    let mut distinct: BTreeSet<Value> = BTreeSet::new();
    for d in &docs {
        let root = Value::Map(d.clone());
        let mut vals = Vec::new();
        local_path.get_all(&root, &mut vals);
        let mut flat: Vec<Value> = vals.into_iter().flat_map(flatten_one).collect();
        if flat.is_empty() {
            flat.push(Value::Null);
        }
        for v in &flat {
            distinct.insert(v.clone());
        }
        per_doc.push(flat);
    }
    // one batched query (chunked), then an in-memory map on the foreign field
    let mut by_value: HashMap<String, Vec<Document>> = HashMap::new();
    let all: Vec<Value> = distinct.into_iter().collect();
    for chunk in all.chunks(1000) {
        let mut f = Document::new();
        f.insert(foreign_field.to_string(), Value::Map(Document::from([("$in".to_string(), Value::Array(chunk.to_vec()))])));
        let found = engine.find_docs(txn, &foreign, &f, &FindOpts::default())?;
        for fd in found {
            let root = Value::Map(fd.clone());
            let mut fv = Vec::new();
            foreign_path.get_all(&root, &mut fv);
            let mut keys: Vec<String> = fv.into_iter().flat_map(flatten_one).map(|v| doc_key(&v)).collect();
            if keys.is_empty() {
                keys.push(doc_key(&Value::Null));
            }
            keys.sort();
            keys.dedup();
            for k in keys {
                by_value.entry(k).or_default().push(fd.clone());
            }
        }
    }
    let mut out = Vec::with_capacity(docs.len());
    for (d, vals) in docs.into_iter().zip(per_doc) {
        let mut joined: Vec<Document> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for v in vals {
            if let Some(list) = by_value.get(&doc_key(&v)) {
                for fd in list {
                    let key = fd.get("_id").map(doc_key).unwrap_or_else(|| doc_key(&Value::Map(fd.clone())));
                    if seen.insert(key) {
                        joined.push(fd.clone());
                    }
                }
            }
        }
        let mut r = Value::Map(d);
        as_path.set(&mut r, Value::Array(joined.into_iter().map(Value::Map).collect()))?;
        out.push(as_doc(r));
    }
    Ok(out)
}

fn flatten_one(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        other => vec![other.clone()],
    }
}

// ------------------------------------------------------------------ traverse

#[derive(Clone, Copy, PartialEq)]
enum Direction {
    Out,
    In,
    Both,
}

fn stage_traverse(engine: &Engine, txn: &mut Txn, base: Option<&CollectionMeta>, docs: Vec<Document>, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    let m = arg.as_map().ok_or_else(|| EngineError::bad("$traverse needs a document"))?;
    let from_e = m.get("from").cloned().unwrap_or(Value::Text("$_id".into()));
    let via = m.get("via").and_then(|v| v.as_str()).unwrap_or("*").to_string();
    let direction = match m.get("direction").and_then(|d| d.as_str()).unwrap_or("out") {
        "out" => Direction::Out,
        "in" => Direction::In,
        "both" => Direction::Both,
        other => return Err(EngineError::bad(format!("$traverse: bad direction {other}"))),
    };
    let (min_d, max_d) = match m.get("depth") {
        None => (1usize, 1usize),
        Some(Value::Array(a)) if a.len() == 2 => (a[0].as_i64().unwrap_or(1).max(0) as usize, a[1].as_i64().unwrap_or(1).max(0) as usize),
        Some(Value::Int(n)) => (1, (*n).max(0) as usize),
        _ => return Err(EngineError::bad("$traverse: depth must be [min, max]")),
    };
    if max_d > 64 {
        return Err(EngineError::bad("$traverse: depth above 64 is not allowed"));
    }
    let node_filter = m.get("filter").and_then(|f| f.as_map()).cloned();
    let as_field = m.get("as").and_then(|v| v.as_str()).unwrap_or("traversed").to_string();
    let as_path = Path::parse(&as_field)?;
    let unique_node = m.get("unique").and_then(|v| v.as_str()).unwrap_or("node") != "path";
    let include_start = m.get("includeStart").map(|v| v.truthy()).unwrap_or(false);
    let start_coll_name = m
        .get("collection")
        .and_then(|c| c.as_str())
        .map(|s| s.to_string())
        .or_else(|| base.map(|b| b.name.clone()))
        .ok_or_else(|| EngineError::bad("$traverse: cannot determine the start collection; set `collection`"))?;

    // Unqualified ref targets live in the start collection's database.
    let start_db = crate::catalog::split_name(&start_coll_name).0.to_string();
    let mut coll_cache: HashMap<String, CollectionMeta> = HashMap::new();
    let mut resolve = |engine: &Engine, name: &str| -> Result<CollectionMeta> {
        if let Some(c) = coll_cache.get(name) {
            return Ok(c.clone());
        }
        let c = engine.resolve_collection(&Engine::qualify(Some(&start_db), name)?)?;
        coll_cache.insert(name.to_string(), c.clone());
        Ok(c)
    };

    let mut out = Vec::with_capacity(docs.len());
    for d in docs {
        let root = Value::Map(d);
        let starts: Vec<Value> = match eval(&from_e, &root, vars)? {
            Value::Array(a) => a,
            Value::Null => Vec::new(),
            other => vec![other],
        };
        // frontier of (collection name, id)
        let mut frontier: Vec<(String, Value)> = starts
            .into_iter()
            .map(|s| match s {
                Value::Ref(r) => (r.collection.clone(), *r.id.clone()),
                other => (start_coll_name.clone(), other),
            })
            .collect();
        let mut visited: HashSet<String> = frontier.iter().map(|(c, id)| format!("{c}\u{0}{}", doc_key(id))).collect();
        let mut results: Vec<Document> = Vec::new();
        if include_start {
            for (c, id) in &frontier {
                let cm = resolve(engine, c)?;
                if let Some(mut doc) = engine.get_doc(txn, &cm, id)? {
                    doc.insert("_depth".into(), Value::Int(0));
                    doc.insert("_collection".into(), Value::Text(c.clone()));
                    results.push(doc);
                }
            }
        }
        for depth in 1..=max_d {
            if frontier.is_empty() {
                break;
            }
            let mut next: Vec<(String, Value)> = Vec::new();
            for (cname, id) in &frontier {
                let cm = resolve(engine, cname)?;
                let mut neighbours: Vec<(String, Value)> = Vec::new();
                if direction != Direction::In {
                    if let Some(doc) = engine.get_doc(txn, &cm, id)? {
                        for (path, r) in crate::index::refs_in(&Value::Map(doc)) {
                            if via == "*" || path == via {
                                neighbours.push((r.collection.clone(), *r.id.clone()));
                            }
                        }
                    }
                }
                if direction != Direction::Out {
                    for (scoll, path, sid) in engine.adjacency_in(txn, &cm, id)? {
                        if via == "*" || path == via {
                            neighbours.push((scoll, sid));
                        }
                    }
                }
                for (nc, nid) in neighbours {
                    let key = format!("{nc}\u{0}{}", doc_key(&nid));
                    if unique_node && !visited.insert(key) {
                        continue;
                    }
                    let ncm = resolve(engine, &nc)?;
                    let Some(mut doc) = engine.get_doc(txn, &ncm, &nid)? else { continue };
                    if let Some(f) = &node_filter {
                        if !filter::matches(f, &Value::Map(doc.clone()))? {
                            continue;
                        }
                    }
                    if depth >= min_d {
                        doc.insert("_depth".into(), Value::Int(depth as i64));
                        doc.insert("_collection".into(), Value::Text(nc.clone()));
                        results.push(doc);
                    }
                    next.push((nc, nid));
                    if results.len() > 100_000 {
                        return Err(EngineError::bad("$traverse: result exceeds 100000 nodes"));
                    }
                }
            }
            frontier = next;
        }
        let mut r = root;
        as_path.set(&mut r, Value::Array(results.into_iter().map(Value::Map).collect()))?;
        out.push(as_doc(r));
    }
    Ok(out)
}

fn stage_graph_lookup(engine: &Engine, txn: &mut Txn, docs: Vec<Document>, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    let m = arg.as_map().ok_or_else(|| EngineError::bad("$graphLookup needs a document"))?;
    let from = m.get("from").and_then(|f| f.as_str()).ok_or_else(|| EngineError::bad("$graphLookup needs from"))?;
    let start_with = m.get("startWith").ok_or_else(|| EngineError::bad("$graphLookup needs startWith"))?;
    let connect_from = m.get("connectFromField").and_then(|f| f.as_str()).ok_or_else(|| EngineError::bad("$graphLookup needs connectFromField"))?;
    let connect_to = m.get("connectToField").and_then(|f| f.as_str()).ok_or_else(|| EngineError::bad("$graphLookup needs connectToField"))?;
    let as_field = m.get("as").and_then(|f| f.as_str()).ok_or_else(|| EngineError::bad("$graphLookup needs as"))?;
    let max_depth = m.get("maxDepth").and_then(|d| d.as_i64()).unwrap_or(64).clamp(0, 64) as usize;
    let depth_field = m.get("depthField").and_then(|d| d.as_str());
    let restrict = m.get("restrictSearchWithMatch").and_then(|f| f.as_map()).cloned();
    let foreign = engine.resolve_collection(from)?;
    let from_path = Path::parse(connect_from)?;
    let as_path = Path::parse(as_field)?;

    let mut out = Vec::with_capacity(docs.len());
    for d in docs {
        let root = Value::Map(d);
        let mut frontier: Vec<Value> = flatten_one(&eval(start_with, &root, vars)?).into_iter().flat_map(|v| flatten_one(&v)).collect();
        let mut seen: HashSet<String> = HashSet::new();
        let mut results: Vec<Document> = Vec::new();
        let mut depth = 0usize;
        while !frontier.is_empty() && depth <= max_depth {
            let mut f = Document::new();
            f.insert(connect_to.to_string(), Value::Map(Document::from([("$in".to_string(), Value::Array(frontier.clone()))])));
            if let Some(r) = &restrict {
                f.insert("$and".into(), Value::Array(vec![Value::Map(r.clone())]));
            }
            let found = engine.find_docs(txn, &foreign, &f, &FindOpts::default())?;
            let mut next: Vec<Value> = Vec::new();
            for mut fd in found {
                let key = fd.get("_id").map(doc_key).unwrap_or_else(|| doc_key(&Value::Map(fd.clone())));
                if !seen.insert(key) {
                    continue;
                }
                let r = Value::Map(fd.clone());
                let mut vals = Vec::new();
                from_path.get_all(&r, &mut vals);
                next.extend(vals.into_iter().flat_map(flatten_one));
                if let Some(df) = depth_field {
                    fd.insert(df.to_string(), Value::Int(depth as i64));
                }
                results.push(fd);
            }
            frontier = next;
            depth += 1;
        }
        let mut r = root;
        as_path.set(&mut r, Value::Array(results.into_iter().map(Value::Map).collect()))?;
        out.push(as_doc(r));
    }
    Ok(out)
}

// ------------------------------------------------------------------ search / knn / geo

/// Parse distances like "10km", "500m", "3mi" (plain numbers are metres).
fn parse_distance_m(v: &Value) -> Result<f64> {
    match v {
        Value::Int(_) | Value::Float(_) => Ok(v.as_f64().unwrap()),
        Value::Text(s) => {
            let s = s.trim();
            let split = s.find(|c: char| c.is_alphabetic()).unwrap_or(s.len());
            let n: f64 = s[..split].trim().parse().map_err(|_| EngineError::bad(format!("bad distance {s}")))?;
            let mult = match s[split..].trim() {
                "" | "m" => 1.0,
                "km" => 1000.0,
                "mi" => 1609.344,
                "ft" => 0.3048,
                other => return Err(EngineError::bad(format!("bad distance unit {other}"))),
            };
            Ok(n * mult)
        }
        _ => Err(EngineError::bad("distance must be a number or string")),
    }
}

/// A ranked candidate list from one retriever: (doc key, score, doc).
type Ranked = Vec<(String, f64, Document)>;

fn weight_of(m: &Document) -> f64 {
    m.get("weight").and_then(|w| w.as_f64()).unwrap_or(1.0)
}

fn stage_search(engine: &Engine, txn: &mut Txn, _base: Option<&CollectionMeta>, input: Input, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    let m = arg.as_map().ok_or_else(|| EngineError::bad("$search needs a document"))?;
    let pre_filter = m.get("filter").and_then(|f| f.as_map()).cloned().unwrap_or_default();
    let limit = m.get("limit").and_then(|l| l.as_i64()).unwrap_or(50).max(1) as usize;
    let fusion = m.get("fusion").and_then(|f| f.as_str()).unwrap_or("rrf").to_string();
    let pool = (limit * 4).max(100);

    // Candidate universe: for a collection source, the filtered collection is
    // only needed for geo/recency and for filtering text hits; for a batch,
    // everything runs in memory.
    let (coll, batch): (Option<CollectionMeta>, Option<Vec<Document>>) = match input {
        Input::Collection(c) => (Some(c), None),
        Input::Docs(d) => (None, Some(d)),
    };
    let filtered_batch = |engine: &Engine, txn: &mut Txn| -> Result<Vec<Document>> {
        match (&coll, &batch) {
            (Some(c), _) => engine.find_docs(txn, c, &pre_filter, &FindOpts::default()),
            (None, Some(b)) => {
                let mut out = Vec::new();
                for d in b {
                    if pre_filter.is_empty() || filter::matches(&pre_filter, &Value::Map(d.clone()))? {
                        out.push(d.clone());
                    }
                }
                Ok(out)
            }
            _ => Ok(Vec::new()),
        }
    };
    let passes = |d: &Document| -> Result<bool> {
        if pre_filter.is_empty() {
            Ok(true)
        } else {
            filter::matches(&pre_filter, &Value::Map(d.clone()))
        }
    };

    let mut lists: Vec<(f64, Ranked)> = Vec::new();
    let mut base_docs: Option<Vec<Document>> = None;

    // --- text
    if let Some(t) = m.get("text").and_then(|t| t.as_map()) {
        let q = eval(t.get("query").ok_or_else(|| EngineError::bad("$search.text needs query"))?, &Value::Null, vars)?;
        let q = TextQuery::parse(&expr::to_string(&q));
        let mut ranked: Ranked = Vec::new();
        if let Some(c) = &coll {
            for (id, score) in engine.text_search(txn, c, &q, pool)? {
                if let Some(doc) = engine.get_doc(txn, c, &id)? {
                    if passes(&doc)? {
                        ranked.push((doc_key(&id), score, doc));
                    }
                }
            }
        } else {
            let docs = base_docs.get_or_insert_with(Vec::new);
            if docs.is_empty() {
                *docs = filtered_batch(engine, txn)?;
            }
            let paths: Vec<String> = match t.get("path") {
                Some(Value::Array(a)) => a.iter().filter_map(|p| p.as_str().map(|s| s.to_string())).collect(),
                Some(Value::Text(p)) => vec![p.clone()],
                _ => Vec::new(),
            };
            for d in docs.iter() {
                let root = Value::Map(d.clone());
                let text = if paths.is_empty() {
                    crate::text::all_text(&root)
                } else {
                    let mut s = String::new();
                    for p in &paths {
                        if let Ok(p) = Path::parse(p) {
                            let mut vals = Vec::new();
                            p.get_all(&root, &mut vals);
                            for v in vals {
                                s.push_str(&crate::text::all_text(v));
                                s.push(' ');
                            }
                        }
                    }
                    s
                };
                if q.matches_text(&text) {
                    let toks = crate::text::tokenize(&text);
                    let hits = toks.iter().filter(|t| q.terms.contains(t)).count() as f64;
                    ranked.push((key_of_doc(d), hits / (toks.len().max(1) as f64).sqrt(), d.clone()));
                }
            }
            ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        }
        lists.push((weight_of(t), ranked));
    }

    // --- vector
    if let Some(v) = m.get("vector").and_then(|v| v.as_map()) {
        let path = v.get("path").and_then(|p| p.as_str()).ok_or_else(|| EngineError::bad("$search.vector needs path"))?;
        let qv = eval(v.get("query").ok_or_else(|| EngineError::bad("$search.vector needs query"))?, &Value::Null, vars)?;
        let qv = query_vector(engine, qv, "$search.vector")?;
        let k = v.get("k").and_then(|k| k.as_i64()).unwrap_or(pool as i64).max(1) as usize;
        let mut ranked: Ranked = Vec::new();
        if let Some(c) = &coll {
            let f = if pre_filter.is_empty() { None } else { Some(&pre_filter) };
            for (id, dist) in engine.vector_search(txn, c, path, &qv, k, f)? {
                if let Some(doc) = engine.get_doc(txn, c, &id)? {
                    ranked.push((doc_key(&id), -(dist as f64), doc));
                }
            }
        } else {
            let docs = base_docs.get_or_insert_with(Vec::new);
            if docs.is_empty() {
                *docs = filtered_batch(engine, txn)?;
            }
            let p = Path::parse(path)?;
            let metric = v.get("metric").and_then(|m| m.as_str()).unwrap_or("cosine");
            let mut scored: Vec<(String, f64, Document)> = docs
                .iter()
                .filter_map(|d| {
                    let vec = p.get(&Value::Map(d.clone()))?.to_vector()?;
                    if vec.len() != qv.len() {
                        return None;
                    }
                    Some((key_of_doc(d), -(crate::hnsw::distance(metric, &qv, &vec) as f64), d.clone()))
                })
                .collect();
            scored.sort_by(|a, b| b.1.total_cmp(&a.1));
            scored.truncate(k);
            ranked = scored;
        }
        lists.push((weight_of(v), ranked));
    }

    // --- geo
    if let Some(g) = m.get("geo").and_then(|g| g.as_map()) {
        let path = Path::parse(g.get("path").and_then(|p| p.as_str()).ok_or_else(|| EngineError::bad("$search.geo needs path"))?)?;
        let near = eval(g.get("near").ok_or_else(|| EngineError::bad("$search.geo needs near"))?, &Value::Null, vars)?;
        let (center, _, _) = near_args(&near)?;
        let decay = g.get("decay").map(parse_distance_m).transpose()?.unwrap_or(10_000.0).max(1.0);
        let docs = base_docs.get_or_insert_with(Vec::new);
        if docs.is_empty() {
            *docs = filtered_batch(engine, txn)?;
        }
        let mut ranked: Ranked = docs
            .iter()
            .filter_map(|d| {
                let root = Value::Map(d.clone());
                let geo = geo_of(path.get(&root)?)?;
                let dist = geo.distance_m(center);
                Some((key_of_doc(d), (-dist / decay).exp(), d.clone()))
            })
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked.truncate(pool);
        lists.push((weight_of(g), ranked));
    }

    // --- recency
    if let Some(r) = m.get("recency").and_then(|r| r.as_map()) {
        let path = Path::parse(r.get("path").and_then(|p| p.as_str()).ok_or_else(|| EngineError::bad("$search.recency needs path"))?)?;
        let half_life = match r.get("halfLife") {
            Some(Value::Text(s)) => time::parse_duration(s)?,
            Some(Value::Duration(d)) => *d,
            Some(other) => other.as_i64().ok_or_else(|| EngineError::bad("halfLife"))?,
            None => 30 * 86_400 * 1_000_000_000,
        }
        .max(1) as f64;
        let now = time::now_nanos();
        let docs = base_docs.get_or_insert_with(Vec::new);
        if docs.is_empty() {
            *docs = filtered_batch(engine, txn)?;
        }
        let mut ranked: Ranked = docs
            .iter()
            .filter_map(|d| {
                let root = Value::Map(d.clone());
                let Value::Timestamp(ts) = path.get(&root)? else { return None };
                let age = (now - ts).max(0) as f64;
                Some((key_of_doc(d), 0.5f64.powf(age / half_life), d.clone()))
            })
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked.truncate(pool);
        lists.push((weight_of(r), ranked));
    }

    if lists.is_empty() {
        return Err(EngineError::bad("$search needs at least one of text, vector, geo, recency"));
    }

    // --- fuse
    let mut fused: HashMap<String, (f64, Document)> = HashMap::new();
    for (weight, ranked) in &lists {
        let (min, max) = ranked.iter().fold((f64::MAX, f64::MIN), |(lo, hi), (_, s, _)| (lo.min(*s), hi.max(*s)));
        for (rank, (key, score, doc)) in ranked.iter().enumerate() {
            let contribution = if fusion == "sum" {
                let norm = if max > min { (score - min) / (max - min) } else { 1.0 };
                weight * norm
            } else {
                weight / (60.0 + rank as f64 + 1.0)
            };
            let e = fused.entry(key.clone()).or_insert_with(|| (0.0, doc.clone()));
            e.0 += contribution;
        }
    }
    let mut out: Vec<(f64, Document)> = fused.into_values().collect();
    out.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| key_of_doc(&a.1).cmp(&key_of_doc(&b.1))));
    out.truncate(limit);
    Ok(out
        .into_iter()
        .map(|(s, mut d)| {
            d.insert("_score".into(), Value::Float(s));
            d
        })
        .collect())
}

fn key_of_doc(d: &Document) -> String {
    match d.get("_id") {
        Some(id) => doc_key(id),
        None => hex::encode(&blake3::hash(&mmdb_types::mcv::encode(&Value::Map(d.clone()))).as_bytes()[..16]),
    }
}

/// A vector query may be given as text when an embedding provider is
/// installed: the text is embedded with the same provider that fills the
/// collection's `embed` fields, so `{"query": "financial results"}` works.
fn query_vector(engine: &Engine, q: Value, what: &str) -> Result<Vec<f32>> {
    if let Some(v) = q.to_vector() {
        return Ok(v);
    }
    if let Value::Text(t) = &q {
        if let Some(ai) = engine.ai() {
            let mut vs = ai.embed(std::slice::from_ref(t))?;
            return vs.pop().ok_or_else(|| EngineError::Other("embedding provider returned nothing".into()));
        }
        return Err(EngineError::bad(format!("{what} query is text but no embedding provider is configured")));
    }
    Err(EngineError::bad(format!("{what} query must be a vector (or text with an embedding provider)")))
}

fn stage_knn(engine: &Engine, txn: &mut Txn, _base: Option<&CollectionMeta>, input: Input, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    let m = arg.as_map().ok_or_else(|| EngineError::bad("$knn needs a document"))?;
    let path_s = m.get("path").and_then(|p| p.as_str()).ok_or_else(|| EngineError::bad("$knn needs path"))?;
    let q = eval(m.get("query").or_else(|| m.get("queryVector")).ok_or_else(|| EngineError::bad("$knn needs query"))?, &Value::Null, vars)?;
    let q = query_vector(engine, q, "$knn")?;
    let k = m.get("k").or_else(|| m.get("limit")).and_then(|k| k.as_i64()).unwrap_or(10).max(1) as usize;
    let as_field = m.get("as").and_then(|a| a.as_str()).unwrap_or("_distance").to_string();
    let f = m.get("filter").and_then(|f| f.as_map()).cloned();
    match input {
        Input::Collection(c) => {
            let hits = engine.vector_search(txn, &c, path_s, &q, k, f.as_ref())?;
            let mut out = Vec::with_capacity(hits.len());
            for (id, dist) in hits {
                if let Some(mut d) = engine.get_doc(txn, &c, &id)? {
                    d.insert(as_field.clone(), Value::Float(dist as f64));
                    out.push(d);
                }
            }
            Ok(out)
        }
        Input::Docs(docs) => {
            let p = Path::parse(path_s)?;
            let metric = m.get("metric").and_then(|m| m.as_str()).unwrap_or("cosine");
            let mut scored: Vec<(f32, Document)> = Vec::new();
            for d in docs {
                if let Some(f) = &f {
                    if !filter::matches(f, &Value::Map(d.clone()))? {
                        continue;
                    }
                }
                let Some(v) = p.get(&Value::Map(d.clone())).and_then(|v| v.to_vector()) else { continue };
                if v.len() != q.len() {
                    continue;
                }
                scored.push((crate::hnsw::distance(metric, &q, &v), d));
            }
            scored.sort_by(|a, b| a.0.total_cmp(&b.0));
            scored.truncate(k);
            Ok(scored
                .into_iter()
                .map(|(dist, mut d)| {
                    d.insert(as_field.clone(), Value::Float(dist as f64));
                    d
                })
                .collect())
        }
    }
}

fn stage_geo_near(engine: &Engine, txn: &mut Txn, input: Input, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    let m = arg.as_map().ok_or_else(|| EngineError::bad("$geoNear needs a document"))?;
    let near = eval(m.get("near").ok_or_else(|| EngineError::bad("$geoNear needs near"))?, &Value::Null, vars)?;
    let (center, _, _) = near_args(&near)?;
    let dist_field = m.get("distanceField").and_then(|d| d.as_str()).unwrap_or("_distance").to_string();
    let max_d = m.get("maxDistance").map(parse_distance_m).transpose()?.unwrap_or(f64::INFINITY);
    let min_d = m.get("minDistance").map(parse_distance_m).transpose()?.unwrap_or(0.0);
    let key_path = m.get("key").and_then(|k| k.as_str()).map(|s| s.to_string());
    let query = m.get("query").and_then(|q| q.as_map()).cloned().unwrap_or_default();
    let docs = match input {
        Input::Collection(c) => engine.find_docs(txn, &c, &query, &FindOpts::default())?,
        Input::Docs(d) => {
            let mut out = Vec::new();
            for doc in d {
                if query.is_empty() || filter::matches(&query, &Value::Map(doc.clone()))? {
                    out.push(doc);
                }
            }
            out
        }
    };
    let mut scored: Vec<(f64, Document)> = Vec::new();
    for d in docs {
        let root = Value::Map(d.clone());
        let geo = match &key_path {
            Some(p) => Path::parse(p)?.get(&root).and_then(geo_of),
            None => first_geo(&root),
        };
        let Some(g) = geo else { continue };
        let dist = g.distance_m(center);
        if dist <= max_d && dist >= min_d {
            scored.push((dist, d));
        }
    }
    scored.sort_by(|a, b| a.0.total_cmp(&b.0));
    let limit = m.get("limit").and_then(|l| l.as_i64()).map(|l| l.max(0) as usize).unwrap_or(usize::MAX);
    Ok(scored
        .into_iter()
        .take(limit)
        .map(|(dist, mut d)| {
            let mut r = Value::Map(d.clone());
            if Path::parse(&dist_field).and_then(|p| p.set(&mut r, Value::Float(dist))).is_ok() {
                d = as_doc(r);
            }
            d
        })
        .collect())
}

fn first_geo(v: &Value) -> Option<mmdb_types::Geometry> {
    match v {
        Value::Geo(g) => Some(g.clone()),
        Value::Map(m) => m.values().find_map(first_geo),
        _ => None,
    }
}

// ------------------------------------------------------------------ window

/// Emit the buckets missing between the first and last bucket of each
/// partition, with values filled by the chosen strategy.
fn fill_buckets(sorted: Vec<Document>, size: i64, fill: &str, accs: &[(String, AccSpec)]) -> Result<Vec<Document>> {
    let names: Vec<&String> = accs.iter().map(|(n, _)| n).collect();
    let mut out: Vec<Document> = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        // one partition = run of equal "partition" values
        let part = sorted[i].get("partition").cloned();
        let mut j = i;
        while j < sorted.len() && sorted[j].get("partition").cloned() == part {
            j += 1;
        }
        let run = &sorted[i..j];
        for (k, cur) in run.iter().enumerate() {
            if k > 0 {
                let prev = &run[k - 1];
                let (Some(Value::Timestamp(pb)), Some(Value::Timestamp(cb))) = (prev.get("bucket"), cur.get("bucket")) else {
                    out.push(cur.clone());
                    continue;
                };
                let gaps = ((cb - pb) / size - 1).max(0);
                for g in 1..=gaps {
                    let mut d = Document::new();
                    d.insert("bucket".into(), Value::Timestamp(pb + g * size));
                    if let Some(p) = &part {
                        d.insert("partition".into(), p.clone());
                    }
                    d.insert("filled".into(), Value::Bool(true));
                    for n in &names {
                        let pv = prev.get(*n).cloned().unwrap_or(Value::Null);
                        let cv = cur.get(*n).cloned().unwrap_or(Value::Null);
                        let v = match fill {
                            "locf" => pv,
                            "zero" => Value::Int(0),
                            "linear" => match (pv.as_f64(), cv.as_f64()) {
                                (Some(a), Some(b)) => Value::Float(a + (b - a) * (g as f64) / ((gaps + 1) as f64)),
                                _ => Value::Null,
                            },
                            _ => Value::Null,
                        };
                        d.insert((*n).clone(), v);
                    }
                    out.push(d);
                }
            }
            out.push(cur.clone());
        }
        i = j;
    }
    Ok(out)
}

/// `$downsample {path, size, of: expr, keep: [...], partitionBy}`: one
/// document per (partition, bucket) with the requested statistics of `of`.
fn stage_downsample(docs: Vec<Document>, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    let spec = arg.as_map().ok_or_else(|| EngineError::bad("$downsample needs a document"))?;
    let path = Path::parse(spec.get("path").and_then(|p| p.as_str()).ok_or_else(|| EngineError::bad("$downsample needs path"))?)?;
    let size = match spec.get("size") {
        Some(Value::Text(s)) => time::parse_duration(s)?,
        Some(Value::Duration(d)) => *d,
        Some(other) => other.as_i64().ok_or_else(|| EngineError::bad("$downsample size"))?,
        None => return Err(EngineError::bad("$downsample needs size")),
    };
    if size <= 0 {
        return Err(EngineError::bad("$downsample size must be positive"));
    }
    let of = spec.get("of").cloned().unwrap_or(Value::Text("$value".into()));
    let keep: Vec<String> = match spec.get("keep") {
        Some(Value::Array(a)) => a.iter().filter_map(|k| k.as_str().map(|s| s.to_string())).collect(),
        None => vec!["avg".into(), "min".into(), "max".into(), "count".into()],
        _ => return Err(EngineError::bad("$downsample keep must be an array")),
    };
    for k in &keep {
        if !matches!(k.as_str(), "avg" | "min" | "max" | "first" | "last" | "count" | "sum") {
            return Err(EngineError::bad(format!("$downsample keep: unknown statistic {k}")));
        }
    }
    let partition_e = spec.get("partitionBy").cloned();
    let mut window = Document::new();
    window.insert("path".into(), Value::Text(path.to_string()));
    window.insert("size".into(), Value::Duration(size));
    if let Some(p) = &partition_e {
        window.insert("partitionBy".into(), p.clone());
    }
    let mut output = Document::new();
    for k in &keep {
        let op = match k.as_str() {
            "avg" => "$avg",
            "min" => "$min",
            "max" => "$max",
            "first" => "$first",
            "last" => "$last",
            "sum" => "$sum",
            _ => "$count",
        };
        let arg = if op == "$count" { Value::Map(Document::new()) } else { of.clone() };
        output.insert(k.clone(), Value::Map(Document::from([(op.to_string(), arg)])));
    }
    window.insert("output".into(), Value::Map(output));
    if let Some(f) = spec.get("fill") {
        window.insert("fill".into(), f.clone());
    }
    stage_window(docs, &Value::Map(Document::from([("$timeBucket".to_string(), Value::Map(window))])), vars)
}

fn stage_window(docs: Vec<Document>, arg: &Value, vars: &Vars) -> Result<Vec<Document>> {
    let m = arg.as_map().ok_or_else(|| EngineError::bad("$window needs a document"))?;
    if m.len() != 1 {
        return Err(EngineError::bad("$window takes exactly one operation"));
    }
    let (op, spec) = m.iter().next().unwrap();
    let spec = spec.as_map().ok_or_else(|| EngineError::bad(format!("$window.{op} needs a document")))?;
    let partition_e = spec.get("partitionBy").cloned();
    let partition_of = |root: &Value| -> Result<Value> {
        match &partition_e {
            Some(e) => eval(e, root, vars),
            None => Ok(Value::Null),
        }
    };
    match op.as_str() {
        "$timeBucket" => {
            let path = Path::parse(spec.get("path").and_then(|p| p.as_str()).ok_or_else(|| EngineError::bad("$timeBucket needs path"))?)?;
            let size = match spec.get("size") {
                Some(Value::Text(s)) => time::parse_duration(s)?,
                Some(Value::Duration(d)) => *d,
                Some(other) => other.as_i64().ok_or_else(|| EngineError::bad("$timeBucket size"))?,
                None => return Err(EngineError::bad("$timeBucket needs size")),
            };
            if size <= 0 {
                return Err(EngineError::bad("$timeBucket size must be positive"));
            }
            let output = spec.get("output").and_then(|o| o.as_map()).cloned().unwrap_or_default();
            // $rate: (last - first) / bucket seconds; collected as $push of the value and finalised here
            let mut rate_fields: Vec<String> = Vec::new();
            let mut output2 = Document::new();
            for (k, v) in &output {
                if let Some(Value::Map(m)) = Some(v) {
                    if m.len() == 1 && m.contains_key("$rate") {
                        rate_fields.push(k.clone());
                        output2.insert(k.clone(), Value::Map(Document::from([("$push".to_string(), m.get("$rate").cloned().unwrap_or(Value::Null))])));
                        continue;
                    }
                }
                output2.insert(k.clone(), v.clone());
            }
            let fill = spec.get("fill").and_then(|f| f.as_str()).map(|s| s.to_string());
            if let Some(f) = &fill {
                if !matches!(f.as_str(), "locf" | "linear" | "zero" | "null") {
                    return Err(EngineError::bad("$timeBucket fill must be locf, linear, zero or null"));
                }
            }
            let accs = parse_acc_fields(&output2, "")?;
            let groups = group_by(&docs, &accs, vars, |root| {
                let Some(Value::Timestamp(ts)) = path.get(root) else { return Ok(Value::Null) };
                let mut k = Document::new();
                k.insert("bucket".into(), Value::Timestamp(time::bucket(*ts, size)));
                k.insert("partition".into(), partition_of(root)?);
                Ok(Value::Map(k))
            })?;
            let mut out = Vec::with_capacity(groups.len());
            for (key, cols) in groups {
                let Value::Map(k) = key else { continue };
                let mut d = Document::new();
                d.insert("bucket".into(), k.get("bucket").cloned().unwrap_or(Value::Null));
                if partition_e.is_some() {
                    d.insert("partition".into(), k.get("partition").cloned().unwrap_or(Value::Null));
                }
                for ((name, spec), vals) in accs.iter().zip(cols) {
                    if rate_fields.contains(name) {
                        let nums: Vec<f64> = vals.iter().filter_map(|v| v.as_f64()).collect();
                        let secs = size as f64 / 1e9;
                        d.insert(
                            name.clone(),
                            match (nums.first(), nums.last()) {
                                (Some(f), Some(l)) if nums.len() >= 2 => Value::Float((l - f) / secs),
                                _ => Value::Null,
                            },
                        );
                    } else {
                        d.insert(name.clone(), finalize_acc(spec, vals)?);
                    }
                }
                out.push(d);
            }
            out.sort_by(|a, b| {
                compare(a.get("partition").unwrap_or(&Value::Null), b.get("partition").unwrap_or(&Value::Null))
                    .then_with(|| compare(a.get("bucket").unwrap(), b.get("bucket").unwrap()))
            });
            if let Some(fill) = fill {
                out = fill_buckets(out, size, &fill, &accs)?;
            }
            Ok(out)
        }
        "$locf" | "$rank" | "$cumulativeSum" => {
            let sort_spec = spec.get("sortBy").and_then(|s| s.as_map()).cloned();
            let path = spec.get("path").and_then(|p| p.as_str()).map(Path::parse).transpose()?;
            let as_field = spec.get("as").and_then(|a| a.as_str()).map(|s| s.to_string());
            // partition, keeping original order inside partitions, then sort each
            let mut parts: Vec<(String, Vec<Document>)> = Vec::new();
            let mut idx: HashMap<String, usize> = HashMap::new();
            for d in docs {
                let k = doc_key(&partition_of(&Value::Map(d.clone()))?);
                let i = *idx.entry(k.clone()).or_insert_with(|| {
                    parts.push((k, Vec::new()));
                    parts.len() - 1
                });
                parts[i].1.push(d);
            }
            let mut out = Vec::new();
            for (_, mut part) in parts {
                if let Some(s) = &sort_spec {
                    sort_docs(&mut part, s)?;
                }
                match op.as_str() {
                    "$locf" => {
                        let path = path.as_ref().ok_or_else(|| EngineError::bad("$locf needs path"))?;
                        let mut last: Option<Value> = None;
                        for d in part {
                            let mut r = Value::Map(d);
                            match path.get(&r) {
                                Some(v) if !v.is_null() => last = Some(v.clone()),
                                _ => {
                                    if let Some(l) = &last {
                                        path.set(&mut r, l.clone())?;
                                    }
                                }
                            }
                            out.push(as_doc(r));
                        }
                    }
                    "$rank" => {
                        let field = as_field.clone().unwrap_or_else(|| "_rank".into());
                        let sort_spec = sort_spec.as_ref().ok_or_else(|| EngineError::bad("$rank needs sortBy"))?;
                        let keys: Vec<Path> = sort_spec.keys().map(|k| Ok(Path::parse(k)?)).collect::<Result<Vec<Path>>>()?;
                        let mut rank = 0i64;
                        let mut prev: Option<Vec<Value>> = None;
                        for (i, d) in part.into_iter().enumerate() {
                            let r = Value::Map(d);
                            let cur: Vec<Value> = keys.iter().map(|p| p.get(&r).cloned().unwrap_or(Value::Null)).collect();
                            if prev.as_ref() != Some(&cur) {
                                rank = i as i64 + 1;
                                prev = Some(cur);
                            }
                            let mut r = r;
                            Path::parse(&field)?.set(&mut r, Value::Int(rank))?;
                            out.push(as_doc(r));
                        }
                    }
                    _ => {
                        let path = path.as_ref().ok_or_else(|| EngineError::bad("$cumulativeSum needs path"))?;
                        let field = as_field.clone().unwrap_or_else(|| "_cumulative".into());
                        let mut sum = 0.0;
                        let mut all_int = true;
                        for d in part {
                            let mut r = Value::Map(d);
                            if let Some(v) = path.get(&r) {
                                if !matches!(v, Value::Int(_)) && v.is_numeric() {
                                    all_int = false;
                                }
                                sum += v.as_f64().unwrap_or(0.0);
                            }
                            let v = if all_int && sum.fract() == 0.0 { Value::Int(sum as i64) } else { Value::Float(sum) };
                            Path::parse(&field)?.set(&mut r, v)?;
                            out.push(as_doc(r));
                        }
                    }
                }
            }
            Ok(out)
        }
        other => Err(EngineError::Unsupported(format!("$window operation {other}"))),
    }
}

// ------------------------------------------------------------------ merge

fn stage_merge(engine: &Engine, txn: &mut Txn, docs: Vec<Document>, arg: &Value) -> Result<Vec<Document>> {
    let (into, on, when_matched, when_not_matched) = match arg {
        Value::Text(s) => (s.clone(), "_id".to_string(), "replace".to_string(), "insert".to_string()),
        Value::Map(m) => (
            m.get("into").and_then(|i| i.as_str()).ok_or_else(|| EngineError::bad("$merge needs into"))?.to_string(),
            m.get("on").and_then(|o| o.as_str()).unwrap_or("_id").to_string(),
            m.get("whenMatched").and_then(|w| w.as_str()).unwrap_or("merge").to_string(),
            m.get("whenNotMatched").and_then(|w| w.as_str()).unwrap_or("insert").to_string(),
        ),
        _ => return Err(EngineError::bad("$merge needs a collection name or document")),
    };
    let coll = engine.ensure_collection(&into)?;
    let on_path = Path::parse(&on)?;
    for d in &docs {
        let root = Value::Map(d.clone());
        let key = on_path.get(&root).cloned();
        let existing: Option<Document> = match (&key, on.as_str()) {
            (Some(k), "_id") => engine.get_doc(txn, &coll, k)?,
            (Some(k), _) => {
                let mut f = Document::new();
                f.insert(on.clone(), k.clone());
                engine.find_docs(txn, &coll, &f, &FindOpts { limit: Some(1), ..Default::default() })?.into_iter().next()
            }
            (None, _) => None,
        };
        match existing {
            Some(old) => {
                let id = old.get("_id").cloned().ok_or_else(|| EngineError::bad("$merge: target document has no _id"))?;
                match when_matched.as_str() {
                    "replace" => {
                        let mut nd = d.clone();
                        nd.insert("_id".into(), id.clone());
                        engine.replace_doc(txn, &coll, &id, nd)?;
                    }
                    "merge" => {
                        let mut nd = old.clone();
                        for (k, v) in d {
                            if k != "_id" {
                                nd.insert(k.clone(), v.clone());
                            }
                        }
                        engine.replace_doc(txn, &coll, &id, nd)?;
                    }
                    "keepExisting" => {}
                    "fail" => return Err(EngineError::bad("$merge: whenMatched: fail and a document matched")),
                    other => return Err(EngineError::bad(format!("$merge: bad whenMatched {other}"))),
                }
            }
            None => match when_not_matched.as_str() {
                "insert" => {
                    engine.insert_doc(txn, &coll, d.clone())?;
                }
                "discard" => {}
                "fail" => return Err(EngineError::bad("$merge: whenNotMatched: fail and no document matched")),
                other => return Err(EngineError::bad(format!("$merge: bad whenNotMatched {other}"))),
            },
        }
    }
    Ok(docs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineOptions;
    use mmdb_types::json;

    fn engine(name: &str) -> Engine {
        let p = std::env::temp_dir().join(format!("mmdb-pipeline-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        Engine::open(&p, EngineOptions::default()).unwrap()
    }

    fn docs(s: &str) -> Vec<Document> {
        json::parse(s).unwrap().as_array().unwrap().iter().map(|d| d.as_map().unwrap().clone()).collect()
    }

    fn run_docs(e: &Engine, input: &str, stages: &str) -> Vec<Document> {
        let stages = json::parse(stages).unwrap().as_array().unwrap().clone();
        let mut txn = e.begin();
        run(e, &mut txn, Source::Docs(docs(input)), &stages, &Vars::new()).unwrap()
    }

    #[test]
    fn match_group_sort_project() {
        let e = engine("group");
        let out = run_docs(
            &e,
            r#"[{"_id":1,"cat":"a","n":3},{"_id":2,"cat":"b","n":5},{"_id":3,"cat":"a","n":7},{"_id":4,"cat":"c","n":1}]"#,
            r#"[{"$match":{"n":{"$gt":1}}},{"$group":{"_id":"$cat","total":{"$sum":"$n"},"cnt":{"$count":{}},"avg":{"$avg":"$n"}}},{"$sort":{"total":-1}},{"$project":{"total":1,"cnt":1,"avg":1}}]"#,
        );
        assert_eq!(
            json::to_string(&Value::Array(out.into_iter().map(Value::Map).collect())),
            r#"[{"_id":"a","avg":5.0,"cnt":2,"total":10},{"_id":"b","avg":5.0,"cnt":1,"total":5}]"#
        );
    }

    #[test]
    fn unwind_bucket_window_facet() {
        let e = engine("window");
        let out = run_docs(&e, r#"[{"_id":1,"tags":["x","y"],"n":3},{"_id":2,"tags":["y"],"n":12}]"#, r#"[{"$unwind":"$tags"},{"$sortByCount":"$tags"}]"#);
        assert_eq!(out[0].get("_id"), Some(&Value::Text("y".into())));
        assert_eq!(out[0].get("count"), Some(&Value::Int(2)));

        let out = run_docs(
            &e,
            r#"[{"n":1},{"n":5},{"n":12},{"n":30}]"#,
            r#"[{"$bucket":{"groupBy":"$n","boundaries":[0,10,20],"default":"other","output":{"c":{"$sum":1},"max":{"$max":"$n"}}}}]"#,
        );
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].get("c"), Some(&Value::Int(2)));

        let out = run_docs(
            &e,
            r#"[{"s":"a","ts":{"$date":"2026-01-01T00:10:00Z"},"v":1},{"s":"a","ts":{"$date":"2026-01-01T00:50:00Z"},"v":3},{"s":"a","ts":{"$date":"2026-01-01T01:05:00Z"},"v":10}]"#,
            r#"[{"$window":{"$timeBucket":{"path":"ts","size":"1h","partitionBy":"$s","output":{"avg":{"$avg":"$v"},"n":{"$count":{}}}}}}]"#,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].get("avg"), Some(&Value::Float(2.0)));
        assert_eq!(out[1].get("n"), Some(&Value::Int(1)));

        let out = run_docs(
            &e,
            r#"[{"k":1,"v":null},{"k":2,"v":5},{"k":3,"v":null}]"#,
            r#"[{"$window":{"$locf":{"path":"v","sortBy":{"k":1}}}},{"$window":{"$cumulativeSum":{"path":"k","sortBy":{"k":1},"as":"run"}}}]"#,
        );
        assert_eq!(out[2].get("v"), Some(&Value::Int(5)));
        assert_eq!(out[2].get("run"), Some(&Value::Int(6)));

        let out = run_docs(&e, r#"[{"n":1},{"n":2}]"#, r#"[{"$facet":{"c":[{"$count":"total"}],"big":[{"$match":{"n":{"$gte":2}}}]}}]"#);
        assert_eq!(out.len(), 1);
        assert_eq!(json::to_string(&Value::Map(out[0].clone())), r#"{"big":[{"n":2}],"c":[{"total":2}]}"#);
    }

    #[test]
    fn knn_and_search_on_docs() {
        let e = engine("knn");
        let out = run_docs(
            &e,
            r#"[{"_id":"a","emb":[1,0],"title":"red running shoes"},{"_id":"b","emb":[0,1],"title":"blue hat"},{"_id":"c","emb":[0.9,0.1],"title":"running socks"}]"#,
            r#"[{"$knn":{"path":"emb","query":[1,0],"k":2,"metric":"l2"}}]"#,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].get("_id"), Some(&Value::Text("a".into())));
        assert_eq!(out[1].get("_id"), Some(&Value::Text("c".into())));

        let out = run_docs(
            &e,
            r#"[{"_id":"a","emb":[1,0],"title":"red running shoes"},{"_id":"b","emb":[0,1],"title":"blue hat"},{"_id":"c","emb":[0.9,0.1],"title":"running socks"}]"#,
            r#"[{"$search":{"text":{"path":"title","query":"running"},"vector":{"path":"emb","query":[1,0],"metric":"l2","weight":1.0},"limit":2}}]"#,
        );
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|d| d.contains_key("_score")));
        assert_eq!(out[0].get("_id"), Some(&Value::Text("a".into())));
    }
}
