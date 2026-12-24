//! A small node on the vendored tiny model, for the tests of mentions, logs and the local API.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use aligner::ingestor::Ingestor;
use aligner::node::{Config, Node};
use aligner::paths::{key_of, resolve, Home};
use relay::clearance::Clearance;
use relay::frames::RetrieveRequest;
use relay::retrieval::{CancelToken, RetrievalContext, RetrievalFailure, RetrievalHandler, RetrievalOutput};

pub fn tiny_model() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../embed/testdata/tiny")
}

pub fn open(home: &Path) -> Arc<Node> {
    let worker = convert::isolate::WorkerCommand {
        program: PathBuf::from(env!("CARGO_BIN_EXE_aligner")),
        args: vec!["convert-worker".into()],
        env: Vec::new(),
    };
    Arc::new(
        Node::open(Config {
            home: Home::at(home),
            model_dir: tiny_model(),
            worker: Some(worker),
            query_threads: 1,
            tabular: true,
            sources_file: None,
            key: Some(secrets::StoreKey::from_bytes([42; 32])),
        })
        .unwrap(),
    )
}

/// Writes folder rules as an earlier classification sync would have left them
/// (`folder` is a directory under the data root, the level its files take).
pub fn classify(home: &Path, rules: &[(&Path, &str)]) {
    std::fs::create_dir_all(home).unwrap();
    let mut m = serde_json::Map::new();
    for (dir, level) in rules {
        m.insert(format!("{}/", key_of(&resolve(dir))), serde_json::json!(level));
    }
    std::fs::write(home.join("security.json"), serde_json::Value::Object(m).to_string()).unwrap();
    std::fs::write(home.join(".security_version"), "1").unwrap();
}

pub fn start(node: &Arc<Node>) -> Arc<Ingestor> {
    let ing = Ingestor::start(node.clone(), governor::Settings::default(), false);
    ing.gov.run_now(None);
    ing
}

pub fn index_all(node: &Arc<Node>) -> Arc<Ingestor> {
    let ing = start(node);
    ing.reconcile_all().join().unwrap();
    assert!(ing.wait_idle(Duration::from_secs(120)), "ingestion did not finish");
    ing
}

pub fn request(v: serde_json::Value) -> RetrieveRequest {
    serde_json::from_value(v).unwrap()
}

pub fn ask(
    h: &aligner::handler::Handler,
    level: &str,
    req: &RetrieveRequest,
) -> Result<RetrievalOutput, RetrievalFailure> {
    let ctx = RetrievalContext {
        request_id: "t".into(),
        level: Clearance::parse(level).unwrap(),
        grant_id: "g".into(),
        session_id: "s".into(),
        cancel: CancelToken::default(),
    };
    h.retrieve(req, &ctx)
}
