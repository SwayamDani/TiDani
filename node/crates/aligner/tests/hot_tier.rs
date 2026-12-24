//! The hot tier at work: promotion after a query, the governor gate, idle demotion (RFC 0002 §3.9).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use aligner::ingestor::Ingestor;
use aligner::node::Node;

fn slots(node: &Node) -> i64 {
    node.index.reader().unwrap().hot_files().unwrap().iter().map(|f| f.slots).sum()
}

fn setup(dir: &std::path::Path) -> (Arc<Node>, Arc<Ingestor>, Vec<index::FileId>) {
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("a.md"),
        "# Birds\n\nThe heron wades in shallow water.\n\nSwallows migrate south in autumn.\n",
    )
    .unwrap();
    let home = dir.join("home");
    let node = common::open(&home);
    node.registry.add(&data).unwrap();
    let ing = common::index_all(&node);
    let files = node.index.reader().unwrap().ledger_page(None, 0, 100).unwrap().iter().map(|f| f.file_id).collect();
    (node, ing, files)
}

fn wait_for(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// One node per test binary: a second node indexing in the same process never finished (shared embedder runtime),
/// so the gate, the promotion and the demotion are checked in turn on one node.
#[test]
fn a_query_promotes_in_the_background_behind_the_governor_and_idle_demotion_drops_it() {
    // The tier is off by default; this test turns it on before the node opens its index.
    std::env::set_var("TIDANI_HOT_TIER", "on");
    let tmp = tempfile::tempdir().unwrap();
    let (node, ing, files) = setup(tmp.path());
    assert!(node.index.has_hot_tier());
    assert_eq!(slots(&node), 0, "nothing is promoted before a query");

    // The governor gate: paused, the job waits.
    ing.gov.pause_now();
    ing.note_queried(files.clone());
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(slots(&node), 0, "the job ran against the governor's pause");
    ing.gov.run_now(None);
    wait_for("promotion after resume", || slots(&node) > 0);
    assert!(ing.wait_idle(Duration::from_secs(60)));
    let promoted = slots(&node);

    // A second query of the same file embeds nothing new.
    ing.note_queried(files.clone());
    assert!(ing.wait_idle(Duration::from_secs(60)));
    assert_eq!(slots(&node), promoted);

    // Demotion: a file queried after the cut stays; one queried before it loses its codes.
    assert_eq!(ing.demote_idle(0).unwrap(), 0);
    assert_eq!(slots(&node), promoted);
    assert_eq!(ing.demote_idle(i64::MAX).unwrap(), files.len());
    assert_eq!(slots(&node), 0);
}
