//! Benchmark-only Tantivy prototype of the keyword index (open question 2).
//!
//! Same corpus, same tokenizer, same deduplication by text as the store:
//! one Tantivy document per distinct chunk text, term frequencies without
//! positions, a fast field for the text id and one for the level. Measures
//! size, per-file commit cost, query latency, delete behaviour and memory.

use crate::corpus::{self, Class};
use crate::gates::{level_of, pct};
use crate::{cli_arg, mem};
use index::{SimpleTokenizer, Tokenizer};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tantivy::collector::{FilterCollector, TopDocs};
use tantivy::query::{BooleanQuery, Occur, Query, TermQuery};
use tantivy::schema::{Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, FAST, INDEXED};
use tantivy::tokenizer::{TextAnalyzer, WhitespaceTokenizer};
use tantivy::{doc, Index, IndexReader, IndexWriter, ReloadPolicy, Term};

pub struct Proto {
    pub index: Index,
    pub terms: Field,
    pub id: Field,
    pub level: Field,
}

impl Proto {
    pub fn create(dir: Option<&Path>) -> Proto {
        let mut sb = Schema::builder();
        let opts = TextOptions::default().set_indexing_options(
            TextFieldIndexing::default().set_tokenizer("ws").set_index_option(IndexRecordOption::WithFreqs),
        );
        let terms = sb.add_text_field("terms", opts);
        let id = sb.add_u64_field("id", INDEXED | FAST);
        let level = sb.add_u64_field("level", FAST);
        let schema = sb.build();
        let index = match dir {
            Some(d) => {
                let _ = std::fs::remove_dir_all(d);
                std::fs::create_dir_all(d).unwrap();
                Index::create_in_dir(d, schema).unwrap()
            }
            None => Index::create_in_ram(schema),
        };
        index.tokenizers().register("ws", TextAnalyzer::from(WhitespaceTokenizer::default()));
        Proto { index, terms, id, level }
    }

    pub fn writer(&self) -> IndexWriter {
        // One indexing thread, like the store's single writer; 15 MB is
        // Tantivy's minimum budget per thread.
        self.index.writer_with_num_threads(1, 15_000_000).unwrap()
    }

    pub fn add(&self, w: &IndexWriter, id: u64, level: u64, terms: &str) {
        w.add_document(doc!(self.terms => terms, self.id => id, self.level => level)).unwrap();
    }

    pub fn reader(&self) -> IndexReader {
        self.index.reader_builder().reload_policy(ReloadPolicy::Manual).try_into().unwrap()
    }

    pub fn query(&self, terms: &[String]) -> BooleanQuery {
        let mut seen = std::collections::HashSet::new();
        let clauses: Vec<(Occur, Box<dyn Query>)> = terms
            .iter()
            .filter(|t| seen.insert(t.as_str()))
            .map(|t| {
                let q: Box<dyn Query> =
                    Box::new(TermQuery::new(Term::from_field_text(self.terms, t), IndexRecordOption::WithFreqs));
                (Occur::Should, q)
            })
            .collect();
        BooleanQuery::new(clauses)
    }

    /// Top `k` ids visible at `max_level`, filtered inside the collector.
    pub fn search(&self, reader: &IndexReader, terms: &[String], max_level: u64, k: usize) -> Vec<(u64, f32)> {
        let searcher = reader.searcher();
        let q = self.query(terms);
        let coll = FilterCollector::new(
            "level".to_string(),
            move |l: u64| l <= max_level,
            TopDocs::with_limit(k).order_by_score(),
        );
        let top = searcher.search(&q, &coll).unwrap();
        top.into_iter()
            .map(|(score, addr)| {
                let seg = searcher.segment_reader(addr.segment_ord);
                (seg.fast_fields().u64("id").unwrap().first(addr.doc_id).unwrap(), score)
            })
            .collect()
    }
}

fn dir_bytes(d: &Path) -> u64 {
    std::fs::read_dir(d)
        .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum())
        .unwrap_or(0)
}

fn terms_joined(tok: &SimpleTokenizer, text: &str) -> String {
    let mut s = String::with_capacity(text.len());
    tok.tokenize(text, &mut |t| {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(t);
    });
    s
}

fn query_terms(tok: &SimpleTokenizer, q: &str) -> Vec<String> {
    index::tokenize::terms_of(tok, q)
}

pub fn run(args: &[String]) {
    let dir = PathBuf::from(cli_arg(args, "--corpus").expect("--corpus"));
    let work = PathBuf::from(cli_arg(args, "--work").expect("--work"));
    let n: usize = cli_arg(args, "--chunks").unwrap_or("100000".into()).parse().unwrap();
    let tdir = work.join("tantivy");
    let tok = SimpleTokenizer;
    let m0 = mem::snapshot();
    let p = Proto::create(Some(&tdir));
    let files: Vec<(Class, String)> = corpus::select(&dir, n);
    // Deduplicate like the store: one document per distinct text.
    let mut by_text: HashMap<u64, u64> = HashMap::new();
    let mut file_docs: Vec<Vec<u64>> = Vec::new();
    let mut text_bytes = 0usize;
    let mut chunks = 0usize;
    let mut w = p.writer();
    let mut per_file_commit_ms = Vec::new();
    let t0 = Instant::now();
    for (fi, (class, rel)) in files.iter().enumerate() {
        let f = corpus::load(&dir, *class, rel);
        let level = level_of(rel) as u64;
        let mut ids = Vec::new();
        for &(s, e) in &f.chunks {
            let t = &f.text[s..e];
            text_bytes += t.len();
            chunks += 1;
            let h = index::hash64(t.as_bytes());
            let next = by_text.len() as u64;
            let id = *by_text.entry(h).or_insert_with(|| {
                p.add(&w, next, level, &terms_joined(&tok, t));
                next
            });
            ids.push(id);
        }
        file_docs.push(ids);
        // The first 300 files: one commit per file, as one transaction per
        // file would need. Then bulk commits every 500 files.
        if fi < 300 {
            let t = Instant::now();
            w.commit().unwrap();
            per_file_commit_ms.push(t.elapsed().as_secs_f64() * 1e3);
        } else if fi % 500 == 0 {
            w.commit().unwrap();
        }
    }
    w.commit().unwrap();
    let build_s = t0.elapsed().as_secs_f64();
    let segs_before = p.index.searchable_segment_ids().unwrap().len();
    w.wait_merging_threads().unwrap();
    let m1 = mem::snapshot();
    println!(
        "tantivy: {chunks} chunks, {} docs, {text_bytes} text bytes, built in {build_s:.1} s ({} files)",
        by_text.len(),
        files.len()
    );
    println!(
        "per-file commit (first 300 files): p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms",
        pct(&mut per_file_commit_ms.clone(), 0.5),
        pct(&mut per_file_commit_ms.clone(), 0.95),
        pct(&mut per_file_commit_ms, 1.0)
    );
    let size = dir_bytes(&tdir);
    println!(
        "size after build: {size} bytes, {:.1} B/chunk, {:.4}x text ({} segments before merge wait, {} after)",
        size as f64 / chunks as f64,
        size as f64 / text_bytes as f64,
        segs_before,
        p.index.searchable_segment_ids().unwrap().len()
    );
    // Size fully merged into one segment.
    let mut w = p.writer();
    let ids = p.index.searchable_segment_ids().unwrap();
    if ids.len() > 1 {
        w.merge(&ids).wait().unwrap();
    }
    w.garbage_collect_files().wait().unwrap();
    let size1 = dir_bytes(&tdir);
    println!("size merged to one segment: {size1} bytes, {:.4}x text", size1 as f64 / text_bytes as f64);
    let mut by_ext: HashMap<String, u64> = HashMap::new();
    for e in std::fs::read_dir(&tdir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let ext = name.rsplit('.').next().unwrap_or("").to_string();
        *by_ext.entry(ext).or_default() += e.metadata().unwrap().len();
    }
    let mut v: Vec<_> = by_ext.into_iter().collect();
    v.sort_by_key(|b| std::cmp::Reverse(b.1));
    println!("  by file type: {v:?}");

    // Queries.
    let mut queries = crate::queries::beir_queries(150);
    queries.extend(crate::queries::corpus_queries(&dir, &files, 120, 60));
    let reader = p.reader();
    let qt: Vec<Vec<String>> = queries.iter().map(|q| query_terms(&tok, q)).collect();
    for q in &qt {
        p.search(&reader, q, 7, 10);
    }
    let mut steady = Vec::new();
    for q in &qt {
        let t = Instant::now();
        p.search(&reader, q, 7, 10);
        steady.push(t.elapsed().as_secs_f64() * 1e3);
    }
    println!(
        "query steady: p50 {:.2} ms p95 {:.2} ms p99 {:.2} ms max {:.2} ms",
        pct(&mut steady.clone(), 0.5),
        pct(&mut steady.clone(), 0.95),
        pct(&mut steady.clone(), 0.99),
        pct(&mut steady, 1.0)
    );
    // Single-file update: delete its docs, add new ones, commit, reload, query.
    let (mut upd, mut after) = (Vec::new(), Vec::new());
    let mut next_id = by_text.len() as u64 + 1_000_000;
    for k in 0..200 {
        let fi = (k * 37) % files.len();
        let (class, rel) = &files[fi];
        let mut f = corpus::load(&dir, *class, rel);
        f.text.push_str(&format!("\n\nEdited at step {k}: zqxedit{k} appended note."));
        let chunks = crate::chunk::chunk(&f.text, class.chunk_chars());
        let t = Instant::now();
        for id in &file_docs[fi] {
            w.delete_term(Term::from_field_u64(p.id, *id));
        }
        let mut ids = Vec::new();
        for &(s, e) in &chunks {
            p.add(&w, next_id, level_of(rel) as u64, &terms_joined(&tok, &f.text[s..e]));
            ids.push(next_id);
            next_id += 1;
        }
        file_docs[fi] = ids;
        w.commit().unwrap();
        reader.reload().unwrap();
        upd.push(t.elapsed().as_secs_f64() * 1e3);
        let q = &qt[k % qt.len()];
        let t = Instant::now();
        p.search(&reader, q, 7, 10);
        after.push(t.elapsed().as_secs_f64() * 1e3);
    }
    println!(
        "single-file update (delete+add+commit+reload): p50 {:.2} ms p95 {:.2} ms max {:.2} ms",
        pct(&mut upd.clone(), 0.5),
        pct(&mut upd.clone(), 0.95),
        pct(&mut upd, 1.0)
    );
    println!(
        "query right after update: p50 {:.2} ms p95 {:.2} ms p99 {:.2} ms",
        pct(&mut after.clone(), 0.5),
        pct(&mut after.clone(), 0.95),
        pct(&mut after, 0.99)
    );
    // Delete half the files.
    let before = dir_bytes(&tdir);
    let t = Instant::now();
    for docs in file_docs.iter().step_by(2) {
        for id in docs {
            w.delete_term(Term::from_field_u64(p.id, *id));
        }
    }
    w.commit().unwrap();
    let del_s = t.elapsed().as_secs_f64();
    w.garbage_collect_files().wait().unwrap();
    let mid = dir_bytes(&tdir);
    let t = Instant::now();
    let ids = p.index.searchable_segment_ids().unwrap();
    w.merge(&ids).wait().unwrap();
    w.garbage_collect_files().wait().unwrap();
    let merge_s = t.elapsed().as_secs_f64();
    let end = dir_bytes(&tdir);
    println!(
        "delete half: {del_s:.1} s; size {before} -> {mid} after commit ({:.1}%) -> {end} after merge ({:.1}%, merge {merge_s:.1} s)",
        100.0 * mid as f64 / before as f64,
        100.0 * end as f64 / before as f64
    );
    w.wait_merging_threads().unwrap();
    let m2 = mem::snapshot();
    println!("memory before: {m0}");
    println!("memory after build: {m1}");
    println!("memory at end: {m2}");
}
