//! A snake_case identifier in a real code file is found by name, and by the words around it,
//! through the full node (convert worker, code chunker, index, retrieval).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use aligner::ingestor::Ingestor;
use aligner::node::{Config, Node};
use aligner::paths::{key_of, resolve, Home};
use relay::clearance::Clearance;

fn tiny_model() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../embed/testdata/tiny")
}

fn worker() -> convert::isolate::WorkerCommand {
    convert::isolate::WorkerCommand {
        program: PathBuf::from(env!("CARGO_BIN_EXE_aligner")),
        args: vec!["convert-worker".into()],
        env: Vec::new(),
    }
}

fn open(home: &Path) -> Arc<Node> {
    Arc::new(
        Node::open(Config {
            home: Home::at(home),
            model_dir: tiny_model(),
            worker: Some(worker()),
            query_threads: 1,
            tabular: true,
            sources_file: None,
            // Stable across reopenings of the same home.
            key: Some(secrets::StoreKey::from_bytes([42; 32])),
        })
        .unwrap(),
    )
}

fn start(node: &Arc<Node>) -> Arc<Ingestor> {
    let ing = Ingestor::start(node.clone(), governor::Settings::default(), false);
    // A busy test machine must not pause the test: the owner override ignores the signals.
    ing.gov.run_now(None);
    ing
}

fn settle(ing: &Arc<Ingestor>) {
    assert!(ing.wait_idle(Duration::from_secs(120)), "ingestion did not finish");
}

fn sources(node: &Arc<Node>, query: &str, verticals: &str) -> Vec<String> {
    let v = aligner::cli::local_search(
        node,
        query,
        Clearance::parse("A").unwrap(),
        10,
        Some("keyword"),
        Some(verticals),
        false,
    )
    .unwrap();
    v["results"].as_array().unwrap().iter().map(|r| r["source"].as_str().unwrap().to_string()).collect()
}

#[test]
fn snake_case_identifier_in_code_is_found_by_name_and_wording() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("src")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        data.join("src/retry.py"),
        "import time\n\n\ndef call_with_retries(fn):\n    # Give up after ithithmor_retry_budget attempts.\n    ithithmor_retry_budget = 7\n    for _ in range(ithithmor_retry_budget):\n        try:\n            return fn()\n        except OSError:\n            time.sleep(1)\n",
    )
    .unwrap();
    std::fs::write(data.join("notes.md"), "# Notes\n\nThe retry policy is described in the wiki.\n").unwrap();
    std::fs::write(home.join(".security_version"), "1").unwrap();

    let node = open(&home);
    node.registry.add(&data).unwrap();
    let ing = start(&node);
    ing.reconcile_all().join().unwrap();
    settle(&ing);

    let want = key_of(&resolve(&data.join("src/retry.py")));
    for q in [
        "ithithmor_retry_budget",
        "what is the value of ithithmor_retry_budget?",
        "where is ithithmor_retry_budget set",
        "ithithmor retry budget",
    ] {
        // The code list leads with the file; the mixed list holds it too.
        let code = sources(&node, q, "code");
        assert_eq!(code.first(), Some(&want), "{q}: {code:?}");
        let both = sources(&node, q, "text,code");
        assert!(both.contains(&want), "{q}: {both:?}");
    }
}
