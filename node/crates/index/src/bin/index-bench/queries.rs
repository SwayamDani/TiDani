//! Query set for latency measurements: real questions from the BEIR query
//! files, identifiers taken from the corpus's code, and CJK snippets.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

pub fn beir_queries(per_set: usize) -> Vec<String> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let mut out = Vec::new();
    for d in ["fiqa", "scifact", "nfcorpus", "arguana"] {
        let p = home.join("swarm-router-lab/data/beir").join(d).join(d).join("queries.jsonl");
        let Ok(f) = std::fs::File::open(p) else {
            continue;
        };
        for line in BufReader::new(f).lines().map_while(Result::ok).take(per_set) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                if let Some(t) = v.get("text").and_then(|t| t.as_str()) {
                    // Arguana queries are whole arguments; keep the first sentence.
                    let t: String = t.split(". ").next().unwrap_or(t).chars().take(200).collect();
                    out.push(t);
                }
            }
        }
    }
    out
}

/// Identifier-like words from code files, and short CJK strings.
pub fn corpus_queries(
    dir: &Path,
    files: &[(crate::corpus::Class, String)],
    n_ident: usize,
    n_cjk: usize,
) -> Vec<String> {
    use crate::corpus::Class;
    let mut idents = Vec::new();
    let mut cjk = Vec::new();
    for (i, (class, rel)) in files.iter().enumerate() {
        if *class == Class::Code && idents.len() < n_ident && i % 7 == 0 {
            let text = std::fs::read_to_string(dir.join(rel)).unwrap_or_default();
            if let Some(w) = text
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|w| {
                    w.len() >= 8
                        && w.len() <= 30
                        && (w.contains('_') || w.chars().skip(1).any(|c| c.is_ascii_uppercase()))
                })
                .nth(3)
            {
                idents.push(w.to_string());
            }
        }
        if *class == Class::Cjk && cjk.len() < n_cjk {
            let text = std::fs::read_to_string(dir.join(rel)).unwrap_or_default();
            for line in text.lines().skip(5).step_by(11).take(3) {
                let s: String = line.chars().filter(|c| !c.is_whitespace()).take(4).collect();
                if s.chars().count() >= 3 {
                    cjk.push(s);
                }
            }
        }
    }
    idents.into_iter().chain(cjk).collect()
}
