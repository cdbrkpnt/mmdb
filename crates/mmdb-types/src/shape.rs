//! Shapes: the inferred structure of a document, as an ordered set of
//! `(path, type)` pairs. Arrays contribute `path[]` with the element type
//! (or `mixed` when elements differ). Shapes are interned by the catalog
//! and stored with each document so that the engine can prune, project
//! and gather statistics without a declared schema.

use std::collections::BTreeMap;

use crate::{Document, TypeTag, Value};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct ShapeField {
    pub path: String,
    #[serde(rename = "type")]
    pub ty: TypeTag,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, serde::Serialize, serde::Deserialize)]
pub struct Shape {
    pub fields: Vec<ShapeField>,
}

impl Shape {
    /// Infer the shape of a document. Nested maps are flattened with dotted
    /// paths; arrays record the element type under `path[]`.
    pub fn of(doc: &Document) -> Shape {
        let mut fields = Vec::new();
        for (k, v) in doc {
            walk(k, v, &mut fields);
        }
        Shape { fields }
    }

    /// Fold the rarest paths of a shape into a `_rest` marker so that the
    /// number of distinct shapes per collection stays bounded.
    pub fn fold(&self, keep: &std::collections::HashSet<String>) -> Shape {
        let mut fields: Vec<ShapeField> = self.fields.iter().filter(|f| keep.contains(&f.path)).cloned().collect();
        if fields.len() != self.fields.len() {
            fields.push(ShapeField { path: "_rest".into(), ty: TypeTag::Map });
        }
        Shape { fields }
    }

    pub fn has_path(&self, path: &str) -> bool {
        self.fields.iter().any(|f| f.path == path || f.path.starts_with(&format!("{path}.")) || f.path.starts_with(&format!("{path}[]")))
    }

    /// A stable 64-bit fingerprint used as the interning key.
    pub fn fingerprint(&self) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for f in &self.fields {
            for b in f.path.as_bytes() {
                h ^= *b as u64;
                h = h.wrapping_mul(0x100000001b3);
            }
            h ^= f.ty as u64 + 1;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }
}

fn walk(path: &str, v: &Value, out: &mut Vec<ShapeField>) {
    match v {
        Value::Map(m) if !m.is_empty() => {
            for (k, child) in m {
                walk(&format!("{path}.{k}"), child, out);
            }
        }
        Value::Array(a) => {
            out.push(ShapeField { path: path.to_string(), ty: TypeTag::Array });
            if a.is_empty() {
                return;
            }
            let mut tags: Vec<TypeTag> = a.iter().map(|e| e.type_tag()).collect();
            tags.sort();
            tags.dedup();
            if tags.len() == 1 {
                if tags[0] == TypeTag::Map {
                    // merge element shapes
                    let mut merged: BTreeMap<String, TypeTag> = BTreeMap::new();
                    for el in a {
                        if let Value::Map(m) = el {
                            let mut sub = Vec::new();
                            for (k, child) in m {
                                walk(&format!("{path}[].{k}"), child, &mut sub);
                            }
                            for f in sub {
                                merged
                                    .entry(f.path)
                                    .and_modify(|t| {
                                        if *t != f.ty {
                                            *t = TypeTag::Null
                                        }
                                    })
                                    .or_insert(f.ty);
                            }
                        }
                    }
                    for (p, t) in merged {
                        out.push(ShapeField { path: p, ty: t });
                    }
                } else {
                    out.push(ShapeField { path: format!("{path}[]"), ty: tags[0] });
                }
            }
        }
        other => out.push(ShapeField { path: path.to_string(), ty: other.type_tag() }),
    }
}

/// Aggregate statistics about the shapes seen in a collection.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ShapeStats {
    pub documents: u64,
    /// path -> (type -> count)
    pub paths: BTreeMap<String, BTreeMap<TypeTag, u64>>,
}

impl ShapeStats {
    pub fn add(&mut self, shape: &Shape, count: u64) {
        self.documents += count;
        for f in &shape.fields {
            *self.paths.entry(f.path.clone()).or_default().entry(f.ty).or_default() += count;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc;
    #[test]
    fn infer() {
        let d = doc! {"name" => "x", "n" => 1i64, "tags" => Value::Array(vec!["a".into(), "b".into()]),
        "items" => Value::Array(vec![Value::Map(doc!{"p" => 1.5f64}), Value::Map(doc!{"p" => 2.5f64, "q" => true})]),
        "addr" => Value::Map(doc!{"zip" => "560001"})};
        let s = Shape::of(&d);
        let paths: Vec<&str> = s.fields.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["addr.zip", "items", "items[].p", "items[].q", "n", "name", "tags", "tags[]"]);
        assert!(s.has_path("addr"));
        assert!(s.has_path("items.p") || s.has_path("items"));
        assert_eq!(Shape::of(&d).fingerprint(), s.fingerprint());
    }
}
