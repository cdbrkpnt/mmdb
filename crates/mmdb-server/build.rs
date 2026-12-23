// Packs the generated documentation site (web/docs/**) into the binary.
// Generates a table of (served path, bytes) in OUT_DIR; an absent directory
// yields an empty table so the crate always builds.
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.push((rel.to_string_lossy().replace('\\', "/"), p.clone()));
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let docs = manifest.join("../../web/docs");
    println!("cargo:rerun-if-changed={}", docs.display());
    let mut files = Vec::new();
    if docs.is_dir() {
        walk(&docs, &docs, &mut files);
        for (_, p) in &files {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("docs_assets.rs");
    let mut f = fs::File::create(&out).unwrap();
    writeln!(f, "pub static DOCS_ASSETS: &[(&str, &[u8])] = &[").unwrap();
    for (rel, p) in &files {
        writeln!(f, "    ({:?}, include_bytes!({:?})),", rel, p.canonicalize().unwrap().display().to_string()).unwrap();
    }
    writeln!(f, "];").unwrap();
}
