//! Tokenisation and BM25 scoring for full-text search.

use std::collections::HashMap;

use mmdb_types::{Path, Value};

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "of", "to", "in", "on", "for", "is", "are", "was", "were", "be", "it", "this", "that", "with", "as", "at", "by", "from",
    "but", "not", "no",
];

/// Lowercase, split on non-alphanumerics, drop stopwords, light stemming.
pub fn tokenize(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() {
            for l in c.to_lowercase() {
                cur.push(l);
            }
        } else if !cur.is_empty() {
            push_token(&mut out, std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        push_token(&mut out, cur);
    }
    out
}

fn push_token(out: &mut Vec<String>, t: String) {
    if t.len() < 2 || STOPWORDS.contains(&t.as_str()) {
        return;
    }
    out.push(stem(&t));
}

/// A light English stemmer: good enough for matching plurals and common
/// suffixes without a full Porter implementation.
pub fn stem(t: &str) -> String {
    let mut s = t.to_string();
    for suf in ["ingly", "edly", "ing", "ies", "ed", "ly", "es", "s"] {
        if s.len() > suf.len() + 3 && s.ends_with(suf) {
            s.truncate(s.len() - suf.len());
            if suf == "ies" {
                s.push('y');
            }
            break;
        }
    }
    s
}

/// Term frequencies for a document over the indexed paths.
pub fn term_freqs(doc: &Value, paths: &[String]) -> (HashMap<String, u32>, u32) {
    let mut tf: HashMap<String, u32> = HashMap::new();
    let mut len = 0u32;
    for p in paths {
        let Ok(path) = Path::parse(p) else { continue };
        let mut vals = Vec::new();
        path.get_all(doc, &mut vals);
        for v in vals {
            collect_text(v, &mut |s| {
                for t in tokenize(s) {
                    *tf.entry(t).or_default() += 1;
                    len += 1;
                }
            });
        }
    }
    (tf, len)
}

fn collect_text(v: &Value, f: &mut dyn FnMut(&str)) {
    match v {
        Value::Text(s) => f(s),
        Value::Array(a) => a.iter().for_each(|x| collect_text(x, f)),
        Value::Map(m) => m.values().for_each(|x| collect_text(x, f)),
        _ => {}
    }
}

/// All text anywhere in a document (for naive `$text` without an index).
pub fn all_text(v: &Value) -> String {
    let mut out = String::new();
    collect_text(v, &mut |s| {
        out.push_str(s);
        out.push(' ');
    });
    out
}

pub struct Bm25 {
    pub k1: f64,
    pub b: f64,
    pub n_docs: f64,
    pub avgdl: f64,
}

impl Bm25 {
    pub fn new(n_docs: u64, total_len: u64) -> Bm25 {
        let n = n_docs.max(1) as f64;
        Bm25 { k1: 1.2, b: 0.75, n_docs: n, avgdl: (total_len as f64 / n).max(1.0) }
    }
    pub fn idf(&self, df: u64) -> f64 {
        let df = df as f64;
        ((self.n_docs - df + 0.5) / (df + 0.5) + 1.0).ln()
    }
    pub fn score(&self, tf: u32, df: u64, doc_len: u32) -> f64 {
        let tf = tf as f64;
        let dl = doc_len as f64;
        self.idf(df) * (tf * (self.k1 + 1.0)) / (tf + self.k1 * (1.0 - self.b + self.b * dl / self.avgdl))
    }
}

/// Parse a query string: words are terms; `"quoted phrases"` become
/// required phrase groups; `-word` excludes.
pub struct TextQuery {
    pub terms: Vec<String>,
    pub phrases: Vec<Vec<String>>,
    pub excluded: Vec<String>,
}

impl TextQuery {
    pub fn parse(q: &str) -> TextQuery {
        let mut terms = Vec::new();
        let mut phrases = Vec::new();
        let mut excluded = Vec::new();
        let mut rest = q;
        while let Some(start) = rest.find('"') {
            let before = &rest[..start];
            collect_terms(before, &mut terms, &mut excluded);
            let after = &rest[start + 1..];
            if let Some(end) = after.find('"') {
                let phrase = tokenize(&after[..end]);
                if !phrase.is_empty() {
                    terms.extend(phrase.iter().cloned());
                    phrases.push(phrase);
                }
                rest = &after[end + 1..];
            } else {
                rest = after;
            }
        }
        collect_terms(rest, &mut terms, &mut excluded);
        terms.sort();
        terms.dedup();
        TextQuery { terms, phrases, excluded }
    }

    /// Naive match against raw text (no index): all terms present, no excluded.
    pub fn matches_text(&self, text: &str) -> bool {
        let toks = tokenize(text);
        let set: std::collections::HashSet<&str> = toks.iter().map(|s| s.as_str()).collect();
        if self.excluded.iter().any(|e| set.contains(e.as_str())) {
            return false;
        }
        if !self.terms.iter().all(|t| set.contains(t.as_str())) {
            return false;
        }
        for ph in &self.phrases {
            if !toks.windows(ph.len()).any(|w| w == ph.as_slice()) {
                return false;
            }
        }
        true
    }
}

fn collect_terms(s: &str, terms: &mut Vec<String>, excluded: &mut Vec<String>) {
    for word in s.split_whitespace() {
        if let Some(neg) = word.strip_prefix('-') {
            excluded.extend(tokenize(neg));
        } else {
            terms.extend(tokenize(word));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tokens() {
        assert_eq!(tokenize("The Running shoes, for trails!"), vec!["runn", "shoe", "trail"]);
        let q = TextQuery::parse("trail \"running shoes\" -cheap");
        assert!(q.matches_text("Great running shoes for a trail"));
        assert!(!q.matches_text("cheap running shoes for a trail"));
    }
}
