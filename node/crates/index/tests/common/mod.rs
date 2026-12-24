#![allow(dead_code)]

pub mod vec;

use index::*;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Counts tokenizer calls, to prove an operation did not re-index text.
#[derive(Default)]
pub struct CountingTokenizer {
    pub calls: AtomicUsize,
}

impl Tokenizer for CountingTokenizer {
    fn version(&self) -> &str {
        SimpleTokenizer.version()
    }
    fn tokenize(&self, text: &str, sink: &mut dyn FnMut(&str)) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        SimpleTokenizer.tokenize(text, sink)
    }
}

/// With `INDEX_TEST_KEY` set, the suites run against keyed (encrypted)
/// indexes: `INDEX_TEST_KEY=1 cargo test -p index`.
pub fn test_key() -> Option<secrets::StoreKey> {
    std::env::var_os("INDEX_TEST_KEY").map(|_| secrets::StoreKey::from_bytes([7u8; 32]))
}

/// A raw connection to an index database (keyed like the index when
/// `INDEX_TEST_KEY` is set).
pub fn open_db(p: impl AsRef<Path>) -> Connection {
    let c = Connection::open(p).unwrap();
    if let Some(k) = test_key() {
        c.execute_batch(&k.derive(secrets::purpose::INDEX_DB).sqlcipher_pragma()).unwrap();
    }
    c
}

pub struct Env {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub idx: Index,
    pub tok: Arc<CountingTokenizer>,
    pub src: SourceId,
}

impl Env {
    pub fn new() -> Env {
        Self::with_options(Options::default())
    }

    pub fn with_options(mut opts: Options) -> Env {
        if opts.key.is_none() {
            opts.key = test_key();
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("files");
        std::fs::create_dir_all(&root).unwrap();
        let tok = Arc::new(CountingTokenizer::default());
        let idx = Index::open(dir.path().join("index.db"), tok.clone(), opts).unwrap();
        let src = idx.writer().source(root.to_str().unwrap()).unwrap();
        Env { dir, root, idx, tok, src }
    }

    pub fn db_path(&self) -> PathBuf {
        self.dir.path().join("index.db")
    }

    /// Writes `text` to `rel` under the source root and returns the update
    /// that indexes it, one chunk per paragraph (blank-line separated).
    pub fn write_file(&self, rel: &str, text: &str, level: i64) -> (FileUpdate, String) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let stat = stat_path(&path).unwrap();
        (update_for(self.src, rel, text, stat, level, false), text.to_string())
    }

    pub fn index(&self, rel: &str, text: &str, level: i64) -> FileId {
        let (u, t) = self.write_file(rel, text, level);
        let p = self.idx.prepare(u, &t).unwrap();
        self.idx.writer().index_file(&p).unwrap()
    }

    pub fn search(&self, q: &str, level: i64) -> Vec<KeywordHit> {
        self.idx.reader().unwrap().keyword_search(q, level, 10).unwrap()
    }

    pub fn paths_for(&self, q: &str, level: i64) -> Vec<String> {
        let r = self.idx.reader().unwrap();
        r.keyword_search(q, level, 10)
            .unwrap()
            .iter()
            .map(|h| r.chunk_location(h.chunk_id, level).unwrap().unwrap().rel_path)
            .collect()
    }
}

pub fn paragraphs(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, _) in text.match_indices("\n\n") {
        if i > start {
            out.push((start, i));
        }
        start = i + 2;
    }
    if start < text.len() {
        out.push((start, text.len()));
    }
    out
}

pub fn update_for(src: SourceId, rel: &str, text: &str, stat: FileStat, level: i64, store_text: bool) -> FileUpdate {
    FileUpdate {
        source_id: src,
        rel_path: rel.into(),
        stat,
        content_hash: content_hash(text.as_bytes()),
        converter: "text".into(),
        converter_version: "1".into(),
        level,
        store_text,
        chunks: paragraphs(text)
            .into_iter()
            .map(|(s, e)| ChunkSpec {
                start: s,
                end: e,
                unit_kind: 0,
                unit_ref: None,
                level,
                band: level.clamp(0, 7) as u8,
            })
            .collect(),
    }
}

/// Checks every invariant the store keeps across tables. Panics with a
/// description on the first violation.
pub fn check_consistency(db: &Path) {
    let c = open_db(db);
    index::keyword::register_tokenizer(&c).unwrap();
    let q = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(
        q("SELECT count(*) FROM texts t WHERE t.refs != (SELECT count(*) FROM chunks c WHERE c.text_id = t.text_id)"),
        0,
        "texts.refs disagrees with chunks"
    );
    assert_eq!(
        q("SELECT count(*) FROM chunks c LEFT JOIN texts t USING (text_id) WHERE t.text_id IS NULL"),
        0,
        "chunk without text"
    );
    assert_eq!(
        q("SELECT count(*) FROM chunks c LEFT JOIN files f USING (file_id) WHERE f.file_id IS NULL"),
        0,
        "chunk without file"
    );
    assert_eq!(
        q("SELECT count(*) FROM chunks c JOIN files f USING (file_id) WHERE f.status NOT IN (1, 4)"),
        0,
        "chunks of a file that is not indexed"
    );
    assert_eq!(q("SELECT count(*) FROM texts"), q("SELECT value FROM meta WHERE key = 'lex_docs'"), "lex_docs");
    assert_eq!(
        q("SELECT coalesce(sum(len), 0) FROM texts"),
        q("SELECT value FROM meta WHERE key = 'lex_len'"),
        "lex_len"
    );
    // Slots: in use and free are disjoint and together are exactly 0..next_slot.
    let next = q("SELECT value FROM meta WHERE key = 'next_slot'");
    assert_eq!(q("SELECT count(*) FROM texts") + q("SELECT count(*) FROM free_slots"), next, "slots leaked or doubled");
    assert_eq!(q("SELECT count(*) FROM texts t JOIN free_slots f ON f.slot = t.slot"), 0, "slot both used and free");
    assert_eq!(q("SELECT count(*) FROM (SELECT slot FROM texts GROUP BY slot HAVING count(*) > 1)"), 0, "slot shared");
    assert_eq!(
        q("SELECT count(*) FROM doc_text d WHERE d.refs != (SELECT count(*) FROM files f WHERE f.doc_text = d.doc_id)"),
        0,
        "doc_text.refs"
    );
    assert_eq!(q("SELECT count(*) FROM lexical_docsize"), q("SELECT count(*) FROM texts"), "keyword rows != texts");
    assert_eq!(
        q("SELECT count(*) FROM texts t LEFT JOIN lexical_docsize d ON d.id = t.text_id WHERE d.id IS NULL"),
        0,
        "text without keyword row"
    );
    c.execute("INSERT INTO lexical (lexical) VALUES ('integrity-check')", []).expect("fts5 integrity-check");
    let ic: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
    assert_eq!(ic, "ok");
}
