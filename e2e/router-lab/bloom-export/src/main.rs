//! bloom-export: the routing Bloom filters of the router lab's simulated computers, built as the node builds them.
//!
//! The node (`node/crates/aligner/src/routing.rs`, `Filters::build`) puts into a band's terms filter the gate terms
//! (`is_gate_term`) whose chunk document frequency on that node is at most MAX_DF, sized for TARGET_FPR with HEADROOM
//! and at most MAX_TERM_FILTER_BITS, the most common terms dropped first when over the cap; each term goes in as
//! `keyed_hash(filter_key(routing_key, terms, lo, hi), term)`. The sizing (`sized`, `capacity_for_bits`) and the
//! `keep_rarest` rule below are copies of that file's functions (they are private to the aligner crate); everything
//! else (tokeniser, `Bloom`, `filter_key`, `keyed_hash`) is the node's crate itself. A lab passage is one chunk.
//!
//! usage: bloom-export TEXTS.jsonl NODES.json QUESTIONS.jsonl OUT.json [--terms gate|words] [--dump-filters N]
//!   TEXTS: one JSON string per line (passage k = line k). NODES: [[passage ids of computer 0], ...].
//!   QUESTIONS: one JSON string per line.
//!   --terms words: counterfactual, every term (not only gate terms) with df <= MAX_DF goes in, same filter rules.
//! OUT: { filter: {stats}, questions: [ { gate: [...], terms: [ {t, m, n:[computers whose filter matches], r:[1 if truly held]} ] } ] }
//!   Per question and term, the lists are kept only when matches m <= max(6, N/4) (a term most computers match says
//!   nothing); otherwise n and r are empty and only m is kept. The exception is a gate term (a term in `gate`, the
//!   shipped lane's probes): its list is always kept in full, because the lane intersects every gate term's list and
//!   a gate term most computers match still rejects the rest.
use std::collections::{HashMap, HashSet};
use std::fs;

use serde_json::{json, Value};
use swarm_tokenizer::{filter_key, is_gate_term, keyed_hash, tokenize_query, Bloom, FilterKind};

const TARGET_FPR: f64 = 0.01;
const MAX_DF: u32 = 256;
const MAX_TERM_FILTER_BITS: u32 = 262_144;
const HEADROOM: f64 = 0.25;
const MAX_TERM_BYTES: usize = 64;

fn capacity_for_bits(bits: u32) -> usize {
    let ln2 = std::f64::consts::LN_2;
    (f64::from(bits) * ln2 * ln2 / -TARGET_FPR.ln()).floor() as usize
}

fn sized(n: usize, max_bits: u32) -> (Bloom, usize) {
    let cap = capacity_for_bits(max_bits);
    let planned = ((n as f64 * (1.0 + HEADROOM)).ceil() as usize + 16).min(cap).max(n.min(cap));
    let mut want = planned;
    loop {
        let b = Bloom::with_capacity(want, TARGET_FPR);
        if b.bit_count() <= max_bits || want <= 1 {
            return (b, want);
        }
        want -= (want / 64).max(1);
    }
}

fn lines(path: &str) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .lines()
        .map(|l| serde_json::from_str::<String>(l).unwrap_or_else(|e| panic!("{path}: bad line: {e}")))
        .collect()
}

fn terms_of(text: &str, words: bool) -> Vec<String> {
    tokenize_query(text)
        .into_iter()
        .map(|t| t.term)
        .filter(|t| if words { !t.is_empty() && t.len() <= MAX_TERM_BYTES } else { is_gate_term(t) })
        .collect()
}

fn b64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..=c.len() {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: bloom-export TEXTS NODES QUESTIONS OUT [--terms gate|words] [--dump-filters N]");
        std::process::exit(2);
    }
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let words = flag("--terms").as_deref() == Some("words");
    let dump: usize = flag("--dump-filters").and_then(|v| v.parse().ok()).unwrap_or(0);

    let texts = lines(&args[1]);
    let nodes: Vec<Vec<usize>> = serde_json::from_str(&fs::read_to_string(&args[2]).expect("nodes")).expect("nodes json");
    let questions = lines(&args[3]);
    let n = nodes.len();

    // One test routing key and one band (lo, hi), as a single-band workspace has.
    let routing_key = [0x5au8; 32];
    let key = filter_key(&routing_key, FilterKind::Terms, "A", "AZ");

    // Terms per passage, interned: the keyed hash of a term is the same on every computer (same filter key).
    let mut vocab: HashMap<String, u32> = HashMap::new();
    let mut names: Vec<String> = Vec::new();
    let mut passage_terms: Vec<Vec<u32>> = Vec::with_capacity(texts.len());
    for t in &texts {
        let mut ids = Vec::new();
        for s in terms_of(t, words) {
            let id = match vocab.get(&s) {
                Some(&i) => i,
                None => {
                    let i = names.len() as u32;
                    names.push(s.clone());
                    vocab.insert(s, i);
                    i
                }
            };
            ids.push(id);
        }
        passage_terms.push(ids);
    }
    let mut hashes: Vec<Option<[u8; 16]>> = vec![None; names.len()];

    let mut blooms: Vec<Bloom> = Vec::with_capacity(n);
    let mut held: Vec<HashSet<u32>> = Vec::with_capacity(n);
    let (mut inserted_all, mut dropped_all, mut bits_all, mut cap_hit) = (0usize, 0usize, 0u64, 0usize);
    let cap = capacity_for_bits(MAX_TERM_FILTER_BITS);
    for pids in &nodes {
        let mut df: HashMap<u32, u32> = HashMap::new();
        for &p in pids {
            for &t in &passage_terms[p] {
                *df.entry(t).or_default() += 1;
            }
        }
        let mut cands: Vec<(u32, u32)> = df.into_iter().filter(|&(_, d)| d <= MAX_DF).map(|(t, d)| (d, t)).collect();
        let (mut bloom, _planned) = sized(cands.len(), MAX_TERM_FILTER_BITS);
        let mut dropped = 0;
        if cands.len() > cap {
            // keep_rarest: lowest df first, ties by keyed hash
            cands.sort_by_cached_key(|&(d, t)| (d, keyed_hash(&key, &names[t as usize])));
            dropped = cands.len() - cap;
            cands.truncate(cap);
            cap_hit += 1;
        }
        let mut set = HashSet::with_capacity(cands.len());
        for &(_, t) in &cands {
            let h = *hashes[t as usize].get_or_insert_with(|| keyed_hash(&key, &names[t as usize]));
            bloom.insert_hash(&h);
            set.insert(t);
        }
        inserted_all += cands.len();
        dropped_all += dropped;
        bits_all += u64::from(bloom.bit_count());
        blooms.push(bloom);
        held.push(set);
    }

    // False-positive rate on terms nobody holds.
    let absent: Vec<[u8; 16]> = (0..20_000).map(|i| keyed_hash(&key, &format!("zzabsent{i}qq"))).collect();
    let fprs: Vec<f64> = blooms.iter().map(|b| absent.iter().filter(|h| b.contains_hash(h)).count() as f64 / absent.len() as f64).collect();
    let fpr_mean = fprs.iter().sum::<f64>() / fprs.len().max(1) as f64;
    let fpr_max = fprs.iter().cloned().fold(0.0, f64::max);

    let keep_lists = (n / 4).max(6);
    let mut out_q: Vec<Value> = Vec::with_capacity(questions.len());
    for q in &questions {
        let mut rows = Vec::new();
        let gate: Vec<String> = tokenize_query(q).into_iter().map(|t| t.term).filter(|t| is_gate_term(t)).collect();
        for term in terms_of(q, words) {
            let h = keyed_hash(&key, &term);
            let id = vocab.get(&term).copied();
            let matched: Vec<usize> = (0..n).filter(|&i| blooms[i].contains_hash(&h)).collect();
            if matched.is_empty() {
                continue;
            }
            if matched.len() > keep_lists && !gate.contains(&term) {
                rows.push(json!({"t": term, "m": matched.len(), "n": [], "r": []}));
                continue;
            }
            let real: Vec<u8> = matched.iter().map(|&i| u8::from(id.is_some_and(|t| held[i].contains(&t)))).collect();
            rows.push(json!({"t": term, "m": matched.len(), "n": matched, "r": real}));
        }
        out_q.push(json!({"gate": gate, "terms": rows}));
    }
    let mut out = json!({
        "filter": {
            "mode": if words { "words" } else { "gate" }, "computers": n, "terms_inserted_mean": inserted_all as f64 / n.max(1) as f64,
            "terms_dropped_total": dropped_all, "filters_over_cap": cap_hit, "bits_mean": bits_all as f64 / n.max(1) as f64,
            "fpr_mean": fpr_mean, "fpr_max": fpr_max, "max_df": MAX_DF, "target_fpr": TARGET_FPR, "max_bits": MAX_TERM_FILTER_BITS,
            "vocab": names.len(),
        },
        "questions": out_q,
    });
    if dump > 0 {
        let filters: Vec<String> = blooms.iter().take(dump).map(|b| b64(&b.to_bytes())).collect();
        out["dump"] = json!({"routing_key": b64(&routing_key), "lo": "A", "hi": "AZ", "filters": filters});
    }
    fs::write(&args[4], serde_json::to_vec(&out).expect("json")).expect("write out");
    println!("{}", serde_json::to_string(&out["filter"]).expect("json"));
}
