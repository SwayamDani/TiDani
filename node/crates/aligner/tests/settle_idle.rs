//! Idle includes settling: when `Ingestor::idle()` first turns true after an ingest, the
//! index write-ahead log has already been truncated, with no further wait.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aligner::ingestor::Ingestor;
use aligner::node::{Config, Node};
use aligner::paths::Home;

fn wal_len(db: PathBuf) -> u64 {
    let mut os = db.into_os_string();
    os.push("-wal");
    std::fs::metadata(PathBuf::from(os)).map(|m| m.len()).unwrap_or(0)
}

#[test]
fn idle_means_the_index_log_is_settled() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    for i in 0..300 {
        let body: String = (0..40)
            .map(|j| {
                format!(
                    "Line {j} of file {i}: the harbour ferry carries cargo number {} to port {}.\n",
                    i * 40 + j,
                    j % 7
                )
            })
            .collect();
        std::fs::write(data.join(format!("f{i}.txt")), body).unwrap();
    }
    std::fs::write(data.join("t.csv"), "region,spend\nnorth,10\nsouth,20\n").unwrap();

    let node = Arc::new(
        Node::open(Config {
            home: Home::at(&home),
            model_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../embed/testdata/tiny"),
            worker: Some(convert::isolate::WorkerCommand {
                program: PathBuf::from(env!("CARGO_BIN_EXE_aligner")),
                args: vec!["convert-worker".into()],
                env: Vec::new(),
            }),
            query_threads: 1,
            tabular: true,
            sources_file: None,
            // Stable across reopenings of the same home.
            key: Some(secrets::StoreKey::from_bytes([42; 32])),
        })
        .unwrap(),
    );
    node.registry.add(&data).unwrap();
    let ing = Ingestor::start(node.clone(), governor::Settings::default(), false);
    ing.gov.run_now(None);
    ing.reconcile_all().join().unwrap();

    // Poll idle() itself, with no settling wait of our own.
    let deadline = Instant::now() + Duration::from_secs(180);
    while !ing.idle() {
        assert!(Instant::now() < deadline, "ingestion did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(wal_len(node.home.index_db()), 0, "index log not truncated when idle");
    assert!(node.index.reader().unwrap().ledger_page(None, 0, 1000).unwrap().len() >= 300);

    let duck = PathBuf::from(format!("{}.wal", node.home.tabular_db().display()));
    println!(
        "tabular.duckdb.wal exists after idle: {}; bytes: {}",
        duck.exists(),
        std::fs::metadata(&duck).map(|m| m.len()).unwrap_or(0)
    );
}
