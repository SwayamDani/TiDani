#![allow(dead_code, missing_docs, clippy::unwrap_used, clippy::expect_used)]

use index::*;
use retrieve::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const DIM: usize = 64;

/// A bag-of-words embedder: each term contributes a fixed pseudo-random
/// vector, the sum is normalised. Texts sharing words have high cosine;
/// unrelated texts are near 0. Deterministic, no model.
pub struct FakeEmbedder {
    pub delay: Duration,
    pub query_calls: AtomicUsize,
    pub passage_calls: AtomicUsize,
}

impl FakeEmbedder {
    pub fn new() -> Self {
        FakeEmbedder { delay: Duration::ZERO, query_calls: AtomicUsize::new(0), passage_calls: AtomicUsize::new(0) }
    }
    pub fn slow(delay: Duration) -> Self {
        FakeEmbedder { delay, ..Self::new() }
    }
    pub fn vector(text: &str) -> Vec<f32> {
        let mut v = vec![0f32; DIM];
        for t in swarm_tokenizer::tokenize_document(text) {
            let mut s = swarm_tokenizer::stable_hash64(t.term.as_bytes());
            for x in v.iter_mut() {
                // splitmix64
                s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = s;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                *x += (z as f64 / u64::MAX as f64 * 2.0 - 1.0) as f32;
            }
        }
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if n > 0.0 {
            v.iter_mut().for_each(|x| *x /= n);
        } else {
            v[0] = 1.0;
        }
        v
    }
}

pub const FAKE_ID: &str = "fake-embedder/1";

impl QueryEmbedder for FakeEmbedder {
    fn identity(&self) -> String {
        FAKE_ID.into()
    }
    fn dims(&self) -> usize {
        DIM
    }
    fn embed_query(&self, text: &str) -> std::result::Result<Vec<f32>, String> {
        self.query_calls.fetch_add(1, Ordering::SeqCst);
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        Ok(Self::vector(text))
    }
    fn embed_passages(&self, texts: &[&str]) -> std::result::Result<Vec<Vec<f32>>, String> {
        self.passage_calls.fetch_add(1, Ordering::SeqCst);
        Ok(texts.iter().map(|t| Self::vector(t)).collect())
    }
}

/// Hand-set weights for tests (not the shipped calibration): relevance
/// rises with the keyword share and coverage of the question.
pub const TEST_TOPIC: Topic = Topic { bias: 0.0, w: [1.0, 0.0, 0.0, 0.0, -4.0], no_match_below: -2.5 };

pub fn test_calibration() -> Calibration {
    let kw = Weights { bias: -3.0, w: [6.0, 3.0, 0.0, 0.0, 0.0, 0.0] };
    let full = Weights { bias: -3.5, w: [6.0, 3.0, 0.0, 0.3, 0.5, 0.0] };
    Calibration {
        model: Some(FAKE_ID.into()),
        tokenizer: "test".into(),
        full,
        keyword_only: kw,
        floor: 0.5,
        floor_keyword_only: 0.5,
        dense_match: 0.95,
        // On topic unless the confidence is very low or what the question
        // names is not here.
        topic_full: TEST_TOPIC,
        topic_keyword_only: TEST_TOPIC,
        provenance: "tests".into(),
    }
}

pub fn test_config() -> Config {
    Config { calibration: test_calibration(), ..Config::default() }
}

pub struct Env {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub idx: Index,
    pub src: SourceId,
}

impl Env {
    pub fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("files");
        std::fs::create_dir_all(&root).unwrap();
        let opts = Options {
            vectors: Some(VectorConfig {
                model_id: "fake".into(),
                model_rev: "1".into(),
                dim: DIM,
                int8: None,
                hot: None,
            }),
            ..Options::default()
        };
        let idx = Index::open(dir.path().join("index.db"), Arc::new(SharedTokenizer::default()), opts).unwrap();
        let src = idx.writer().source(root.to_str().unwrap()).unwrap();
        Env { dir, root, idx, src }
    }

    /// Writes `text` under the root and indexes it, one chunk per
    /// blank-line-separated paragraph, all at `level`.
    pub fn add(&self, rel: &str, text: &str, level: i64) -> FileId {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let stat = stat_path(&path).unwrap();
        let mut chunks = Vec::new();
        let mut start = 0;
        for part in text.split("\n\n") {
            let end = start + part.len();
            if !part.trim().is_empty() {
                chunks.push(ChunkSpec { start, end, unit_kind: 0, unit_ref: None, level, band: 0 });
            }
            start = end + 2;
        }
        let update = FileUpdate {
            source_id: self.src,
            rel_path: rel.into(),
            stat,
            content_hash: content_hash(text.as_bytes()),
            converter: "text".into(),
            converter_version: "1".into(),
            level,
            store_text: false,
            chunks: chunks.clone(),
        };
        let mut p = self.idx.prepare(update, text).unwrap();
        for i in self.idx.chunks_needing_vectors(&p).unwrap() {
            let c = &chunks[i];
            let v = FakeEmbedder::vector(&text[c.start..c.end]);
            self.idx.attach_vector(&mut p, i, &v).unwrap();
        }
        self.idx.writer().index_file(&p).unwrap()
    }

    pub fn retriever(&self, emb: Option<Arc<FakeEmbedder>>) -> Retriever {
        let e = emb.map(|e| e as Arc<dyn QueryEmbedder>);
        Retriever::new(self.idx.clone(), e, test_config())
    }
}

/// A small mixed corpus: prose at levels 0 and 5, code, and fillers.
pub fn corpus(env: &Env) {
    env.add(
        "notes/budget.md",
        "Quarterly budget review for the platform team.\n\nThe budget grew by four percent, mostly hosting and support contracts.\n\nTravel spending fell after the offsite was cancelled.",
        0,
    );
    env.add(
        "notes/garden.txt",
        "Tomatoes need full sun and regular watering.\n\nPrune basil before it flowers to keep the leaves sweet.",
        0,
    );
    env.add(
        "secret/merger.txt",
        "Project xylophone is the planned merger with Contoso.\n\nThe xylophone budget is held in escrow; reference PRJ-7781-ZZ for the board.",
        5,
    );
    env.add(
        "src/parser.rs",
        "fn parse_header(input: &str) -> Result<Header, ParseError> {\n    // returns ERR_PARSE_0042 when the magic bytes are missing\n    todo()\n}",
        0,
    );
    for i in 0..12 {
        env.add(
            &format!("notes/errors-{i}.txt"),
            &format!("Error handling in the parser, part {i}: errors are reported with context and the parser recovers at the next line."),
            0,
        );
    }
    env.add(
        "notes/colours.txt",
        "The flag shows blue green red stripes.\n\nThe logo uses red green blue in that order.",
        0,
    );
}
