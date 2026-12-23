//! Chooses how to find candidate documents for a filter: by `_id`, through
//! a path index, through the text index, or by scanning the collection.

use std::collections::BTreeSet;

use mmdb_types::Value;

use crate::catalog::{CollectionMeta, IndexKind, IndexMeta};
use crate::engine::Engine;
use crate::error::Result;
use crate::filter::{geo_of, geo_shape_arg, near_args, text_query_of};
use crate::geo_index;
use crate::keys;
use crate::txn::Txn;
use mmdb_types::Document;
use mmdb_types::{Geometry, Path};

#[derive(Debug)]
pub enum Plan {
    /// Exact candidate ids (still filtered afterwards).
    Ids { ids: Vec<Value>, scores: Option<Vec<f64>>, via: String },
    /// Full collection scan.
    Scan,
}

impl Plan {
    pub fn describe(&self) -> String {
        match self {
            Plan::Ids { ids, via, .. } => format!("{via} ({} candidates)", ids.len()),
            Plan::Scan => "collection scan".into(),
        }
    }
}

#[derive(Clone, Copy)]
enum Bound<'a> {
    Inclusive(&'a Value),
    Exclusive(&'a Value),
    Open,
}

/// Equality / `$in` / range information for one path in a filter.
struct PathPred<'a> {
    eq: Option<Vec<&'a Value>>, // one or more equal candidates
    lo: Bound<'a>,
    hi: Bound<'a>,
}

fn pred_for<'a>(filter: &'a Document, path: &str) -> Option<PathPred<'a>> {
    let v = filter.get(path)?;
    match v {
        Value::Map(m) if !m.is_empty() && m.keys().all(|k| k.starts_with('$')) => {
            let mut p = PathPred { eq: None, lo: Bound::Open, hi: Bound::Open };
            let mut usable = false;
            for (op, arg) in m {
                match op.as_str() {
                    "$eq" => {
                        p.eq = Some(vec![arg]);
                        usable = true;
                    }
                    "$in" => {
                        let a = arg.as_array()?;
                        if a.iter().any(|x| matches!(x, Value::Map(_)) || matches!(x, Value::Array(_))) {
                            return None;
                        }
                        p.eq = Some(a.iter().collect());
                        usable = true;
                    }
                    "$gt" => {
                        p.lo = Bound::Exclusive(arg);
                        usable = true;
                    }
                    "$gte" => {
                        p.lo = Bound::Inclusive(arg);
                        usable = true;
                    }
                    "$lt" => {
                        p.hi = Bound::Exclusive(arg);
                        usable = true;
                    }
                    "$lte" => {
                        p.hi = Bound::Inclusive(arg);
                        usable = true;
                    }
                    "$exists" | "$ne" | "$nin" | "$regex" | "$options" | "$not" | "$type" | "$size" | "$all" | "$elemMatch" | "$mod" | "$startsWith"
                    | "$within" => {}
                    _ => return None,
                }
            }
            if usable {
                Some(p)
            } else {
                None
            }
        }
        Value::Map(_) | Value::Array(_) => None, // whole-document equality: scan
        scalar => Some(PathPred { eq: Some(vec![scalar]), lo: Bound::Open, hi: Bound::Open }),
    }
}

fn collect_and<'a>(filter: &'a Document, out: &mut Vec<&'a Document>) {
    out.push(filter);
    if let Some(Value::Array(parts)) = filter.get("$and") {
        for p in parts {
            if let Some(m) = p.as_map() {
                collect_and(m, out);
            }
        }
    }
}

pub fn plan(engine: &Engine, txn: &mut Txn, coll: &CollectionMeta, filter: &Document) -> Result<Plan> {
    let mut conj: Vec<&Document> = Vec::new();
    collect_and(filter, &mut conj);

    // 1. _id
    for f in &conj {
        if let Some(p) = pred_for(f, "_id") {
            if let Some(eq) = p.eq {
                let ids: Vec<Value> = eq.into_iter().cloned().collect();
                return Ok(Plan::Ids { ids, scores: None, via: "_id lookup".into() });
            }
            if !matches!((p.lo, p.hi), (Bound::Open, Bound::Open)) {
                let (lo, hi) = id_range(coll.id, p.lo, p.hi);
                let mut ids = Vec::new();
                txn.scan_stream(&engine.store, &lo, &hi, |k, _| {
                    if let Some(id) = keys::doc_id_from_key(k) {
                        ids.push(id);
                    }
                    Ok(true)
                })?;
                return Ok(Plan::Ids { ids, scores: None, via: "_id range".into() });
            }
        }
    }

    // 1b. time-series: a range on the time field is an _id range, since ids
    // are [timestamp, uuid] and sort by time.
    if let Some(ts) = &coll.timeseries {
        for f in &conj {
            if let Some(p) = pred_for(f, &ts.time_field) {
                if matches!((p.lo, p.hi), (Bound::Open, Bound::Open)) && p.eq.is_none() {
                    continue;
                }
                let (lo_v, hi_v) = match p.eq {
                    Some(eqs) => {
                        let mut ts_vals: Vec<&Value> = eqs.into_iter().filter(|v| matches!(v, Value::Timestamp(_))).collect();
                        ts_vals.sort();
                        match (ts_vals.first(), ts_vals.last()) {
                            (Some(a), Some(b)) => (Bound::Inclusive(a), Bound::Inclusive(b)),
                            _ => continue,
                        }
                    }
                    None => (p.lo, p.hi),
                };
                let prefix = keys::doc_prefix(coll.id);
                // key prefix shared by every id [timestamp, *]: the array key without its terminator
                let time_prefix = |v: &Value| {
                    let mut k = keys::doc_key(coll.id, &Value::Array(vec![v.clone()]));
                    k.pop();
                    k
                };
                let lo_k = match lo_v {
                    Bound::Open => prefix.clone(),
                    Bound::Inclusive(v) => time_prefix(v),
                    Bound::Exclusive(v) => keys::prefix_end(&time_prefix(v)),
                };
                let hi_k = match hi_v {
                    Bound::Open => keys::prefix_end(&prefix),
                    Bound::Inclusive(v) => keys::prefix_end(&time_prefix(v)),
                    Bound::Exclusive(v) => time_prefix(v),
                };
                let mut ids = Vec::new();
                txn.scan_stream(&engine.store, &lo_k, &hi_k, |k, _| {
                    if let Some(id) = keys::doc_id_from_key(k) {
                        ids.push(id);
                    }
                    Ok(true)
                })?;
                return Ok(Plan::Ids { ids, scores: None, via: format!("_id range (timeseries {})", ts.time_field) });
            }
        }
    }

    // 2. text index
    for f in &conj {
        if let Some(t) = f.get("$text") {
            let indexes = engine.catalog().indexes_of(coll.id).into_iter().cloned().collect::<Vec<_>>();
            if let Some(ix) = indexes.iter().find(|i| matches!(i.kind, IndexKind::Text { .. })) {
                let q = text_query_of(t)?;
                let scored = engine.text_search_index(txn, ix, &q, usize::MAX)?;
                let (ids, scores): (Vec<Value>, Vec<f64>) = scored.into_iter().unzip();
                return Ok(Plan::Ids { ids, scores: Some(scores), via: format!("text index {}", ix.name) });
            }
        }
    }

    // 3. geo index for $near / $geoWithin / $geoIntersects
    let indexes: Vec<IndexMeta> = engine.catalog().indexes_of(coll.id).into_iter().cloned().collect();
    for f in &conj {
        for (path, cond) in f.iter() {
            let Some(ops) = cond.as_map() else { continue };
            let Some(ix) = indexes.iter().find(|i| matches!(&i.kind, IndexKind::Geo { path: p } if p == path)) else { continue };
            if let Some(arg) = ops.get("$near").or_else(|| ops.get("$nearSphere")) {
                let (center, max_d, _) = near_args(arg)?;
                let mut ids = geo_candidates(engine, txn, ix, center, max_d)?;
                order_by_distance(engine, txn, coll, path, center, &mut ids)?;
                return Ok(Plan::Ids { ids, scores: None, via: format!("geo index {}", ix.name) });
            }
            if let Some(arg) = ops.get("$geoWithin").or_else(|| ops.get("$geoIntersects")) {
                let shape = geo_shape_arg(arg)?;
                let (min, max) = shape.bbox();
                let cells = geo_index::cover_bbox(min, max, geo_index::POINT_PRECISION, geo_index::MAX_CELLS);
                let ids = scan_cells(engine, txn, ix, &cells)?;
                return Ok(Plan::Ids { ids, scores: None, via: format!("geo index {}", ix.name) });
            }
        }
    }

    // 4. path indexes: prefer unique equality, then equality, then range
    let indexes: Vec<IndexMeta> = engine.catalog().indexes_of(coll.id).into_iter().cloned().collect();
    let mut best: Option<(usize, &IndexMeta, Vec<Vec<Value>>, Option<(Vec<u8>, Vec<u8>)>)> = None;
    for ix in &indexes {
        let IndexKind::Path { paths, unique, .. } = &ix.kind else { continue };
        // leading columns with equality
        let mut eq_prefix: Vec<Vec<Value>> = vec![Vec::new()];
        let mut n_eq: usize = 0;
        let mut range: Option<(Bound, Bound)> = None;
        for p in paths {
            let pred = conj.iter().find_map(|f| pred_for(f, p));
            match pred {
                Some(PathPred { eq: Some(eqs), .. }) => {
                    let mut next = Vec::new();
                    for pre in &eq_prefix {
                        for e in &eqs {
                            let mut c = pre.clone();
                            c.push((*e).clone());
                            next.push(c);
                        }
                    }
                    eq_prefix = next;
                    n_eq += 1;
                }
                Some(PathPred { lo, hi, .. }) if !matches!((lo, hi), (Bound::Open, Bound::Open)) => {
                    range = Some((lo, hi));
                    break;
                }
                _ => break,
            }
        }
        if n_eq == 0 && range.is_none() {
            continue;
        }
        let score = n_eq * 10 + if *unique && n_eq == paths.len() { 100 } else { 0 } + if range.is_some() { 5 } else { 0 };
        if best.as_ref().map(|b| score > b.0).unwrap_or(true) {
            let r = range.map(|(lo, hi)| {
                // single range applies to the first non-equality column; use the first prefix only
                let pre = eq_prefix.first().cloned().unwrap_or_default();
                index_range(ix.id, &pre, lo, hi)
            });
            best = Some((score, ix, eq_prefix, r));
        }
    }
    if let Some((_, ix, prefixes, range)) = best {
        let n = ix.paths().len();
        let mut ids: Vec<Value> = Vec::new();
        let mut seen: BTreeSet<Value> = BTreeSet::new();
        if let Some((lo, hi)) = range {
            txn.scan_stream(&engine.store, &lo, &hi, |k, _| {
                if let Some(id) = keys::index_entry_id(k, n) {
                    if seen.insert(id.clone()) {
                        ids.push(id);
                    }
                }
                Ok(true)
            })?;
        } else {
            for pre in prefixes {
                let lo = keys::index_lookup_prefix(ix.id, &pre);
                let hi = keys::prefix_end(&lo);
                txn.scan_stream(&engine.store, &lo, &hi, |k, _| {
                    if let Some(id) = keys::index_entry_id(k, n) {
                        if seen.insert(id.clone()) {
                            ids.push(id);
                        }
                    }
                    Ok(true)
                })?;
            }
        }
        return Ok(Plan::Ids { ids, scores: None, via: format!("index {}", ix.name) });
    }
    Ok(Plan::Scan)
}

fn id_range(coll: u32, lo: Bound, hi: Bound) -> (Vec<u8>, Vec<u8>) {
    let prefix = keys::doc_prefix(coll);
    let lo_k = match lo {
        Bound::Open => prefix.clone(),
        Bound::Inclusive(v) => keys::doc_key(coll, v),
        Bound::Exclusive(v) => keys::prefix_end(&keys::doc_key(coll, v)),
    };
    let hi_k = match hi {
        Bound::Open => keys::prefix_end(&prefix),
        Bound::Inclusive(v) => keys::prefix_end(&keys::doc_key(coll, v)),
        Bound::Exclusive(v) => keys::doc_key(coll, v),
    };
    (lo_k, hi_k)
}

fn index_range(index: u32, pre: &[Value], lo: Bound, hi: Bound) -> (Vec<u8>, Vec<u8>) {
    let base = keys::index_lookup_prefix(index, pre);
    let with = |v: &Value| {
        let mut p = pre.to_vec();
        p.push(v.clone());
        keys::index_lookup_prefix(index, &p)
    };
    let lo_k = match lo {
        Bound::Open => base.clone(),
        Bound::Inclusive(v) => with(v),
        Bound::Exclusive(v) => keys::prefix_end(&with(v)),
    };
    let hi_k = match hi {
        Bound::Open => keys::prefix_end(&base),
        Bound::Inclusive(v) => keys::prefix_end(&with(v)),
        Bound::Exclusive(v) => with(v),
    };
    (lo_k, hi_k)
}

/// Ids of documents indexed under any of `cells`: entries at finer
/// precision (prefix scan) and coarser ones (exact ancestor cells).
fn scan_cells(engine: &Engine, txn: &mut Txn, ix: &IndexMeta, cells: &[String]) -> Result<Vec<Value>> {
    let mut seen: BTreeSet<Vec<u8>> = BTreeSet::new();
    let mut ids = Vec::new();
    let mut scanned: BTreeSet<String> = BTreeSet::new();
    let mut collect = |engine: &Engine, txn: &mut Txn, lo: Vec<u8>, hi: Vec<u8>, ids: &mut Vec<Value>| -> Result<()> {
        for (k, _) in txn.scan(&engine.store, &lo, &hi)? {
            if let Some(id) = keys::index_entry_id(&k, 1) {
                if seen.insert(mmdb_types::key::encode(&id)) {
                    ids.push(id);
                }
            }
        }
        Ok(())
    };
    for cell in cells {
        // finer: every cell string starting with `cell`
        let mut lo = keys::index_lookup_prefix(ix.id, &[Value::Text(cell.clone())]);
        lo.truncate(lo.len() - 2); // drop the text terminator so it is a prefix match
        let hi = keys::prefix_end(&lo);
        collect(engine, txn, lo, hi, &mut ids)?;
        // coarser: exact ancestor cells (polygon coverings)
        for anc in geo_index::ancestors(cell) {
            if !scanned.insert(anc.clone()) {
                continue;
            }
            let lo = keys::index_lookup_prefix(ix.id, &[Value::Text(anc)]);
            let hi = keys::prefix_end(&lo);
            collect(engine, txn, lo, hi, &mut ids)?;
        }
    }
    Ok(ids)
}

/// Candidates for `$near`: a circle covering when the radius is bounded,
/// otherwise rings of neighbour cells widening until enough are found.
fn geo_candidates(engine: &Engine, txn: &mut Txn, ix: &IndexMeta, center: (f64, f64), max_d: f64) -> Result<Vec<Value>> {
    if max_d.is_finite() {
        let cells = geo_index::cover_circle(center, max_d);
        return scan_cells(engine, txn, ix, &cells);
    }
    // unbounded: widen from a ~5 km cell outwards; stop when we have a
    // reasonable candidate set or the cells cover most of the world
    let mut precision = 5usize;
    loop {
        let c0 = geo_index::encode(center.0, center.1, precision);
        let mut cells = vec![c0.clone()];
        cells.extend(geo_index::neighbors(&c0));
        let ids = scan_cells(engine, txn, ix, &cells)?;
        if ids.len() >= 100 || precision == 1 {
            return Ok(ids);
        }
        precision -= 1;
    }
}

fn order_by_distance(engine: &Engine, txn: &mut Txn, coll: &CollectionMeta, path: &str, center: (f64, f64), ids: &mut Vec<Value>) -> Result<()> {
    let p = Path::parse(path)?;
    let mut with_d: Vec<(f64, Value)> = Vec::with_capacity(ids.len());
    for id in ids.drain(..) {
        let d = match engine.get_doc(txn, coll, &id)? {
            Some(doc) => {
                let root = Value::Map(doc);
                let mut vals = Vec::new();
                p.get_all(&root, &mut vals);
                vals.iter()
                    .flat_map(|v| match v {
                        Value::Array(a) if geo_of(v).is_none() => a.iter().filter_map(geo_of).collect::<Vec<Geometry>>(),
                        other => geo_of(other).into_iter().collect(),
                    })
                    .map(|g| g.distance_m(center))
                    .fold(f64::INFINITY, f64::min)
            }
            None => f64::INFINITY,
        };
        with_d.push((d, id));
    }
    with_d.sort_by(|a, b| a.0.total_cmp(&b.0));
    ids.extend(with_d.into_iter().map(|(_, id)| id));
    Ok(())
}
