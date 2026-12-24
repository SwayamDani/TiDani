//! End to end with the vendored tiny model: index a directory of mixed files (text,
//! Markdown, code, CSV, HTML through the convert worker in this binary), retrieve through the
//! relay handler at two clearance levels, follow edits, renames and deletes, and restart.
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

/// The files (absolute keys) whose results contain `needle`, searching for `query` at `level`.
fn found(node: &Arc<Node>, query: &str, level: &str, needle: &str) -> Vec<String> {
    let v = aligner::cli::local_search(
        node,
        query,
        Clearance::parse(level).unwrap(),
        10,
        Some("keyword"),
        Some("text,code"),
        false,
    )
    .unwrap();
    let mut out: Vec<String> = v["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["text"].as_str().unwrap().contains(needle))
        .map(|r| r["source"].as_str().unwrap().to_string())
        .collect();
    out.sort();
    out.dedup();
    out
}

fn all_sources(node: &Arc<Node>, query: &str, level: &str) -> Vec<String> {
    let v = aligner::cli::local_search(
        node,
        query,
        Clearance::parse(level).unwrap(),
        10,
        Some("keyword"),
        Some("text,code"),
        false,
    )
    .unwrap();
    v["results"].as_array().unwrap().iter().map(|r| r["source"].as_str().unwrap().to_string()).collect()
}

fn ledger(node: &Arc<Node>) -> Vec<(String, String, Option<String>)> {
    let r = node.index.reader().unwrap();
    let mut out: Vec<_> = r
        .ledger_page(None, 0, 1000)
        .unwrap()
        .into_iter()
        .map(|f| {
            let s = match f.status {
                index::Status::Indexed => "indexed",
                index::Status::Skipped => "skipped",
                index::Status::Failed => "failed",
                index::Status::Stale => "stale",
            };
            (f.rel_path, s.to_string(), f.reason)
        })
        .collect();
    out.sort();
    out
}

#[test]
fn index_retrieve_follow_changes_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("secret")).unwrap();
    std::fs::create_dir_all(data.join("src")).unwrap();
    std::fs::write(data.join("notes.md"), "# Notes\n\nThe harbour code word is zebrafinch.\n\nNothing else here.\n")
        .unwrap();
    std::fs::write(data.join("secret/plan.txt"), "The vault combination is quokkaseven.\n").unwrap();
    std::fs::write(data.join("src/main.py"), "# marmoset\nTOTAL = 3\n").unwrap();
    std::fs::write(data.join("table.csv"), "region,spend\nnorth,10\nsouth,20 wombatrow\n").unwrap();
    std::fs::write(
        data.join("page.html"),
        "<html><body><nav>menu</nav><main><h1>Title</h1><p>The ferry leaves at pelicandawn.</p></main></body></html>",
    )
    .unwrap();
    std::fs::write(data.join("image.png"), [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13]).unwrap();
    std::fs::write(data.join("draft.txt.tmp"), "ignored by .swarmignore: ocelotignored\n").unwrap();

    // Classifications as an earlier sync would have left them: secret/ is C, the rest A.
    std::fs::create_dir_all(&home).unwrap();
    let secret_key = format!("{}/", key_of(&resolve(&data.join("secret"))));
    std::fs::write(home.join("security.json"), serde_json::json!({ secret_key: "C" }).to_string()).unwrap();
    std::fs::write(home.join(".security_version"), "1").unwrap();

    let node = open(&home);
    let src = node.registry.add(&data).unwrap();
    let ing = start(&node);
    ing.reconcile_all().join().unwrap();
    settle(&ing);

    // Every discovered file is in the ledger with a state; the ignored one is not discovered.
    let l = ledger(&node);
    let names: Vec<&str> = l.iter().map(|(p, _, _)| p.as_str()).collect();
    assert_eq!(
        names,
        vec!["image.png", "notes.md", "page.html", "secret/plan.txt", "src/main.py", "table.csv"],
        "{l:?}"
    );
    for (p, s, r) in &l {
        if p == "image.png" {
            assert_eq!((s.as_str(), r.as_deref()), ("skipped", Some("no_text_layer")), "{l:?}");
        } else {
            assert_eq!(s, "indexed", "{p}: {r:?}");
        }
    }

    let notes = key_of(&resolve(&data.join("notes.md")));
    let plan = key_of(&resolve(&data.join("secret/plan.txt")));
    assert_eq!(found(&node, "zebrafinch", "A", "zebrafinch"), vec![notes.clone()]);
    assert_eq!(found(&node, "marmoset", "A", "marmoset"), vec![key_of(&resolve(&data.join("src/main.py")))]);
    assert_eq!(
        found(&node, "pelicandawn", "A", "pelicandawn"),
        vec![key_of(&resolve(&data.join("page.html")))],
        "HTML through the worker"
    );
    assert!(found(&node, "wombatrow", "A", "wombatrow").len() == 1, "CSV as text");
    // The classified file never appears below its level, and does at it.
    assert!(all_sources(&node, "quokkaseven vault combination", "A").iter().all(|s| *s != plan));
    assert!(all_sources(&node, "quokkaseven vault combination", "B").iter().all(|s| *s != plan));
    assert_eq!(found(&node, "quokkaseven", "C", "quokkaseven"), vec![plan.clone()]);
    // The CSV's table is in the tabular store at level A.
    let tables = node.tabular.as_ref().unwrap().tables(0).unwrap();
    assert!(tables.iter().any(|t| t.rel_path == "table.csv"), "{tables:?}");
    assert!(found(&node, "ocelotignored", "ZZ", "ocelotignored").is_empty());

    // Edit: the new text is served, the old never again.
    std::fs::write(
        data.join("notes.md"),
        "# Notes\n\nA new first paragraph shifts every offset.\n\nThe harbour code word is zebrafinchtwo.\n",
    )
    .unwrap();
    ing.submit(&src, "notes.md", false, governor::Priority::High, true);
    settle(&ing);
    assert_eq!(found(&node, "zebrafinchtwo", "A", "zebrafinchtwo"), vec![notes.clone()]);
    assert!(found(&node, "zebrafinch", "A", "zebrafinch.").is_empty());

    // Rename found by a scan: the new path is served, the old is gone, the row is reused.
    let before = node.index.reader().unwrap().file_by_path(ing.sid(&src).unwrap(), "src/main.py").unwrap().unwrap();
    std::fs::rename(data.join("src/main.py"), data.join("src/app.py")).unwrap();
    ing.reconcile_all().join().unwrap();
    settle(&ing);
    let app = key_of(&resolve(&data.join("src/app.py")));
    assert_eq!(found(&node, "marmoset", "A", "marmoset"), vec![app.clone()]);
    let after = node.index.reader().unwrap().file_by_path(ing.sid(&src).unwrap(), "src/app.py").unwrap().unwrap();
    assert_eq!(before.file_id, after.file_id, "a move keeps its ledger row (no re-embedding)");

    // The watcher: a file edited and one deleted are picked up without a scan.
    ing.start_watcher().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(
        data.join("page.html"),
        "<html><body><main><p>The ferry now leaves at heronnoon.</p></main></body></html>",
    )
    .unwrap();
    std::fs::remove_file(data.join("table.csv")).unwrap();
    let mut ok = false;
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(100));
        if ing.idle()
            && found(&node, "heronnoon", "A", "heronnoon").len() == 1
            && found(&node, "wombatrow", "A", "wombatrow").is_empty()
        {
            ok = true;
            break;
        }
    }
    assert!(ok, "watcher events were not acted on: {:?}", ledger(&node));
    assert!(found(&node, "pelicandawn", "A", "pelicandawn").is_empty());
    assert!(!node.tabular.as_ref().unwrap().tables(0).unwrap().iter().any(|t| t.rel_path == "table.csv"));
    ing.stop_watcher();

    // Restart: ledger and index survive, and a file deleted while stopped is dropped.
    let before = ledger(&node);
    ing.gov.shutdown();
    drop(ing);
    node.release_ingest_embedder();
    aligner::serve::close(node);
    std::fs::remove_file(data.join("secret/plan.txt")).unwrap();

    let node = open(&home);
    assert_eq!(ledger(&node), before, "the ledger survives a restart");
    assert_eq!(
        found(&node, "zebrafinchtwo", "A", "zebrafinchtwo"),
        vec![notes.clone()],
        "the index survives a restart"
    );
    let ing = start(&node);
    ing.reconcile_all().join().unwrap();
    settle(&ing);
    assert!(found(&node, "quokkaseven", "ZZ", "quokkaseven").is_empty(), "deleted while stopped");
    assert!(!ledger(&node).iter().any(|(p, _, _)| p == "secret/plan.txt"));
    ing.gov.shutdown();
    drop(ing);
    aligner::serve::close(node);
}
