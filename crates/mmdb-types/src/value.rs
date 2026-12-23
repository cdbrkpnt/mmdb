use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::geo::Geometry;

/// A document is a map from field name to value. Keys are kept sorted so
/// that two documents with the same content have the same encoding.
pub type Document = BTreeMap<String, Value>;

/// A typed pointer to another document.
#[derive(Debug, Clone, PartialEq)]
pub struct Ref {
    pub collection: String,
    pub id: Box<Value>,
}

/// The closed set of value types mmdb understands.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    /// Nanoseconds since the Unix epoch, UTC.
    Timestamp(i64),
    /// Nanoseconds.
    Duration(i64),
    Uuid([u8; 16]),
    Ref(Ref),
    Array(Vec<Value>),
    Map(Document),
    Vector(Vec<f32>),
    Geo(Geometry),
    /// Reference to a blob in the blob store.
    Blob {
        hash: [u8; 32],
        len: u64,
    },
}

/// The type tag of a value: used by shapes and by `$type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TypeTag {
    Null,
    Bool,
    Int,
    Float,
    Text,
    Bytes,
    Timestamp,
    Duration,
    Uuid,
    Ref,
    Array,
    Map,
    Vector,
    Geo,
    Blob,
}

impl TypeTag {
    pub fn name(self) -> &'static str {
        match self {
            TypeTag::Null => "null",
            TypeTag::Bool => "bool",
            TypeTag::Int => "int",
            TypeTag::Float => "float",
            TypeTag::Text => "text",
            TypeTag::Bytes => "bytes",
            TypeTag::Timestamp => "timestamp",
            TypeTag::Duration => "duration",
            TypeTag::Uuid => "uuid",
            TypeTag::Ref => "ref",
            TypeTag::Array => "array",
            TypeTag::Map => "map",
            TypeTag::Vector => "vector",
            TypeTag::Geo => "geo",
            TypeTag::Blob => "blob",
        }
    }
    pub fn parse(s: &str) -> Option<TypeTag> {
        Some(match s {
            "null" => TypeTag::Null,
            "bool" | "boolean" => TypeTag::Bool,
            "int" | "long" | "integer" => TypeTag::Int,
            "float" | "double" | "number" => TypeTag::Float,
            "text" | "string" => TypeTag::Text,
            "bytes" | "binData" => TypeTag::Bytes,
            "timestamp" | "date" => TypeTag::Timestamp,
            "duration" => TypeTag::Duration,
            "uuid" => TypeTag::Uuid,
            "ref" => TypeTag::Ref,
            "array" => TypeTag::Array,
            "map" | "object" | "document" => TypeTag::Map,
            "vector" => TypeTag::Vector,
            "geo" | "geometry" => TypeTag::Geo,
            "blob" => TypeTag::Blob,
            _ => return None,
        })
    }
}

impl Value {
    pub fn type_tag(&self) -> TypeTag {
        match self {
            Value::Null => TypeTag::Null,
            Value::Bool(_) => TypeTag::Bool,
            Value::Int(_) => TypeTag::Int,
            Value::Float(_) => TypeTag::Float,
            Value::Text(_) => TypeTag::Text,
            Value::Bytes(_) => TypeTag::Bytes,
            Value::Timestamp(_) => TypeTag::Timestamp,
            Value::Duration(_) => TypeTag::Duration,
            Value::Uuid(_) => TypeTag::Uuid,
            Value::Ref(_) => TypeTag::Ref,
            Value::Array(_) => TypeTag::Array,
            Value::Map(_) => TypeTag::Map,
            Value::Vector(_) => TypeTag::Vector,
            Value::Geo(_) => TypeTag::Geo,
            Value::Blob { .. } => TypeTag::Blob,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e18 => Some(*f as i64),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_map(&self) -> Option<&Document> {
        match self {
            Value::Map(m) => Some(m),
            _ => None,
        }
    }
    pub fn as_map_mut(&mut self) -> Option<&mut Document> {
        match self {
            Value::Map(m) => Some(m),
            _ => None,
        }
    }
    pub fn as_vector(&self) -> Option<&Vec<f32>> {
        match self {
            Value::Vector(v) => Some(v),
            Value::Array(_) => None,
            _ => None,
        }
    }
    /// Accept both `$vector` values and plain numeric arrays as vectors.
    pub fn to_vector(&self) -> Option<Vec<f32>> {
        match self {
            Value::Vector(v) => Some(v.clone()),
            Value::Array(a) => a.iter().map(|x| x.as_f64().map(|f| f as f32)).collect(),
            _ => None,
        }
    }
    pub fn is_numeric(&self) -> bool {
        matches!(self, Value::Int(_) | Value::Float(_))
    }

    /// Truthiness as used by `$cond`, `$and` in expressions.
    pub fn truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Int(i) => *i != 0,
            Value::Float(f) => *f != 0.0,
            _ => true,
        }
    }

    pub fn map(doc: Document) -> Value {
        Value::Map(doc)
    }
    pub fn text<S: Into<String>>(s: S) -> Value {
        Value::Text(s.into())
    }

    /// Rough in-memory size in bytes, used for budgets.
    pub fn approx_size(&self) -> usize {
        match self {
            Value::Null | Value::Bool(_) => 1,
            Value::Int(_) | Value::Float(_) | Value::Timestamp(_) | Value::Duration(_) => 8,
            Value::Text(s) => s.len() + 4,
            Value::Bytes(b) => b.len() + 4,
            Value::Uuid(_) => 16,
            Value::Ref(r) => r.collection.len() + r.id.approx_size() + 4,
            Value::Array(a) => 4 + a.iter().map(|v| v.approx_size()).sum::<usize>(),
            Value::Map(m) => 4 + m.iter().map(|(k, v)| k.len() + v.approx_size() + 4).sum::<usize>(),
            Value::Vector(v) => 4 + v.len() * 4,
            Value::Geo(g) => g.approx_size(),
            Value::Blob { .. } => 40,
        }
    }
}

/// Class rank used for cross-type ordering. Numbers of either kind share
/// one class so that `1 < 1.5 < 2` holds across `Int` and `Float`.
fn class(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Int(_) | Value::Float(_) => 2,
        Value::Text(_) => 3,
        Value::Bytes(_) => 4,
        Value::Timestamp(_) => 5,
        Value::Duration(_) => 6,
        Value::Uuid(_) => 7,
        Value::Ref(_) => 8,
        Value::Array(_) => 9,
        Value::Map(_) => 10,
        Value::Vector(_) => 11,
        Value::Geo(_) => 12,
        Value::Blob { .. } => 13,
    }
}

/// Total order over values. NaN sorts below every other float.
pub fn compare(a: &Value, b: &Value) -> Ordering {
    let (ca, cb) = (class(a), class(b));
    if ca != cb {
        return ca.cmp(&cb);
    }
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Float(x), Value::Float(y)) => x.total_cmp(y),
        (Value::Int(x), Value::Float(y)) => (*x as f64).total_cmp(y),
        (Value::Float(x), Value::Int(y)) => x.total_cmp(&(*y as f64)),
        (Value::Text(x), Value::Text(y)) => x.cmp(y),
        (Value::Bytes(x), Value::Bytes(y)) => x.cmp(y),
        (Value::Timestamp(x), Value::Timestamp(y)) => x.cmp(y),
        (Value::Duration(x), Value::Duration(y)) => x.cmp(y),
        (Value::Uuid(x), Value::Uuid(y)) => x.cmp(y),
        (Value::Ref(x), Value::Ref(y)) => x.collection.cmp(&y.collection).then_with(|| compare(&x.id, &y.id)),
        (Value::Array(x), Value::Array(y)) => {
            for (p, q) in x.iter().zip(y.iter()) {
                let c = compare(p, q);
                if c != Ordering::Equal {
                    return c;
                }
            }
            x.len().cmp(&y.len())
        }
        (Value::Map(x), Value::Map(y)) => {
            for ((kx, vx), (ky, vy)) in x.iter().zip(y.iter()) {
                let c = kx.cmp(ky).then_with(|| compare(vx, vy));
                if c != Ordering::Equal {
                    return c;
                }
            }
            x.len().cmp(&y.len())
        }
        (Value::Vector(x), Value::Vector(y)) => {
            for (p, q) in x.iter().zip(y.iter()) {
                let c = p.total_cmp(q);
                if c != Ordering::Equal {
                    return c;
                }
            }
            x.len().cmp(&y.len())
        }
        (Value::Geo(x), Value::Geo(y)) => x.canonical_bytes().cmp(&y.canonical_bytes()),
        (Value::Blob { hash: hx, .. }, Value::Blob { hash: hy, .. }) => hx.cmp(hy),
        _ => Ordering::Equal,
    }
}

impl Eq for Value {}
impl PartialOrd for Value {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Value {
    fn cmp(&self, other: &Self) -> Ordering {
        compare(self, other)
    }
}

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}
impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Float(v)
    }
}
impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::Text(v.to_string())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::Text(v)
    }
}
impl From<Document> for Value {
    fn from(v: Document) -> Self {
        Value::Map(v)
    }
}
impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Self {
        Value::Array(v)
    }
}

/// Build a document from pairs.
#[macro_export]
macro_rules! doc {
    ($($k:expr => $v:expr),* $(,)?) => {{
        let mut m = $crate::Document::new();
        $( m.insert($k.to_string(), $crate::Value::from($v)); )*
        m
    }};
}
