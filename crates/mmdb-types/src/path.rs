//! Dotted paths into documents: `a.b[2].c` or Mongo-style `a.b.2.c`.

use crate::{Document, Result, TypeError, Value};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Seg {
    Field(String),
    Index(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Path(pub Vec<Seg>);

impl Path {
    pub fn parse(s: &str) -> Result<Path> {
        if s.is_empty() {
            return Err(TypeError::Path("empty path".into()));
        }
        let mut segs = Vec::new();
        for part in s.split('.') {
            let mut rest = part;
            if rest.is_empty() {
                return Err(TypeError::Path(s.into()));
            }
            // field name possibly followed by [n][m]
            if let Some(b) = rest.find('[') {
                let name = &rest[..b];
                if !name.is_empty() {
                    segs.push(Seg::Field(name.to_string()));
                }
                rest = &rest[b..];
                while let Some(stripped) = rest.strip_prefix('[') {
                    let close = stripped.find(']').ok_or_else(|| TypeError::Path(s.into()))?;
                    let n: usize = stripped[..close].parse().map_err(|_| TypeError::Path(s.into()))?;
                    segs.push(Seg::Index(n));
                    rest = &stripped[close + 1..];
                }
                if !rest.is_empty() {
                    return Err(TypeError::Path(s.into()));
                }
            } else if let Ok(n) = rest.parse::<usize>() {
                segs.push(Seg::Index(n));
            } else {
                segs.push(Seg::Field(rest.to_string()));
            }
        }
        Ok(Path(segs))
    }

    pub fn field(name: &str) -> Path {
        Path(vec![Seg::Field(name.to_string())])
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn first_field(&self) -> Option<&str> {
        match self.0.first() {
            Some(Seg::Field(f)) => Some(f),
            _ => None,
        }
    }

    /// Get a single value. Numeric segments index arrays; field segments on
    /// arrays return `None` (use [`Path::get_all`] for multikey semantics).
    pub fn get<'a>(&self, v: &'a Value) -> Option<&'a Value> {
        let mut cur = v;
        for seg in &self.0 {
            cur = match (seg, cur) {
                (Seg::Field(f), Value::Map(m)) => m.get(f)?,
                (Seg::Index(i), Value::Array(a)) => a.get(*i)?,
                (Seg::Field(f), Value::Array(a)) => {
                    // Mongo compatibility: a numeric-looking field on an array
                    if let Ok(i) = f.parse::<usize>() {
                        a.get(i)?
                    } else {
                        return None;
                    }
                }
                _ => return None,
            };
        }
        Some(cur)
    }

    /// Get all values reachable by this path, descending into arrays at
    /// field segments. This is the multikey semantics used by filters and
    /// indexes: `tags: "x"` matches a document whose `tags` array contains "x".
    pub fn get_all<'a>(&self, v: &'a Value, out: &mut Vec<&'a Value>) {
        fn walk<'a>(segs: &[Seg], cur: &'a Value, out: &mut Vec<&'a Value>) {
            if segs.is_empty() {
                out.push(cur);
                return;
            }
            match (&segs[0], cur) {
                (Seg::Field(f), Value::Map(m)) => {
                    if let Some(next) = m.get(f) {
                        walk(&segs[1..], next, out);
                    }
                }
                (Seg::Index(i), Value::Array(a)) => {
                    if let Some(next) = a.get(*i) {
                        walk(&segs[1..], next, out);
                    }
                }
                (Seg::Field(f), Value::Array(a)) => {
                    if let Ok(i) = f.parse::<usize>() {
                        if let Some(next) = a.get(i) {
                            walk(&segs[1..], next, out);
                        }
                    }
                    for el in a {
                        if matches!(el, Value::Map(_)) {
                            walk(segs, el, out);
                        }
                    }
                }
                _ => {}
            }
        }
        walk(&self.0, v, out);
    }

    /// Set a value, creating intermediate maps (and extending arrays) as needed.
    pub fn set(&self, root: &mut Value, new: Value) -> Result<()> {
        let mut cur = root;
        let n = self.0.len();
        for (i, seg) in self.0.iter().enumerate() {
            let last = i + 1 == n;
            match seg {
                Seg::Field(f) => {
                    if !matches!(cur, Value::Map(_)) {
                        if matches!(cur, Value::Null) {
                            *cur = Value::Map(Document::new());
                        } else {
                            return Err(TypeError::Path(format!("cannot set field {f} on non-map")));
                        }
                    }
                    let m = cur.as_map_mut().unwrap();
                    if last {
                        m.insert(f.clone(), new);
                        return Ok(());
                    }
                    cur = m.entry(f.clone()).or_insert(Value::Null);
                }
                Seg::Index(ix) => {
                    if matches!(cur, Value::Null) {
                        *cur = Value::Array(Vec::new());
                    }
                    let a = match cur {
                        Value::Array(a) => a,
                        _ => return Err(TypeError::Path(format!("cannot index non-array at {ix}"))),
                    };
                    while a.len() <= *ix {
                        a.push(Value::Null);
                    }
                    if last {
                        a[*ix] = new;
                        return Ok(());
                    }
                    cur = &mut a[*ix];
                }
            }
        }
        Ok(())
    }

    /// Remove the value at this path. Returns the removed value if any.
    pub fn remove(&self, root: &mut Value) -> Option<Value> {
        let (last, prefix) = self.0.split_last()?;
        let parent = if prefix.is_empty() { root } else { Path(prefix.to_vec()).get_mut(root)? };
        match (last, parent) {
            (Seg::Field(f), Value::Map(m)) => m.remove(f),
            (Seg::Index(i), Value::Array(a)) if *i < a.len() => Some(a.remove(*i)),
            _ => None,
        }
    }

    pub fn get_mut<'a>(&self, v: &'a mut Value) -> Option<&'a mut Value> {
        let mut cur = v;
        for seg in &self.0 {
            cur = match (seg, cur) {
                (Seg::Field(f), Value::Map(m)) => m.get_mut(f)?,
                (Seg::Index(i), Value::Array(a)) => a.get_mut(*i)?,
                _ => return None,
            };
        }
        Some(cur)
    }
}

impl std::fmt::Display for Path {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, seg) in self.0.iter().enumerate() {
            match seg {
                Seg::Field(s) => {
                    if i > 0 {
                        f.write_str(".")?;
                    }
                    f.write_str(s)?;
                }
                Seg::Index(n) => write!(f, "[{n}]")?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc;
    #[test]
    fn get_set_multikey() {
        let mut d = Value::Map(doc! {"a" => Value::Array(vec![Value::Map(doc!{"b" => 1i64}), Value::Map(doc!{"b" => 2i64})])});
        let p = Path::parse("a.b").unwrap();
        let mut out = Vec::new();
        p.get_all(&d, &mut out);
        assert_eq!(out, vec![&Value::Int(1), &Value::Int(2)]);
        assert_eq!(Path::parse("a[1].b").unwrap().get(&d), Some(&Value::Int(2)));
        assert_eq!(Path::parse("a.1.b").unwrap().get(&d), Some(&Value::Int(2)));
        Path::parse("x.y.z").unwrap().set(&mut d, Value::Int(9)).unwrap();
        assert_eq!(Path::parse("x.y.z").unwrap().get(&d), Some(&Value::Int(9)));
        assert_eq!(Path::parse("x.y.z").unwrap().remove(&mut d), Some(Value::Int(9)));
        assert_eq!(Path::parse("x.y").unwrap().to_string(), "x.y");
    }
}
