//! What the node streams while watched never holds a name, a path, a statement or a question,
//! even after real retrievals about a file with a marker in its name (RFC 0002 §10).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

mod common;

use std::sync::Arc;

use aligner::handler::Handler;
use aligner::nodelog::{self, local, stream, Level};
use common::*;
use relay::logs::LogBuffer;
use serde_json::json;

#[test]
fn the_streamed_buffer_holds_no_marker_after_real_retrievals() {
    let buffer = Arc::new(LogBuffer::default());
    nodelog::install(buffer.clone());

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("ZQXMARKERFILE_notes.txt"), "The harbour ledger names the zebrafinch.\n").unwrap();
    std::fs::write(data.join("sheet.csv"), "region,count\nnorth,10\n").unwrap();
    let node = open(&home);
    node.registry.add(&data).unwrap();
    let _ing = index_all(&node);
    let handler = Handler::new(node.clone(), None);

    let ask_all = |v: serde_json::Value| {
        let _ = ask(&handler, "B", &request(v));
    };
    ask_all(
        json!({"mode": "search", "query": "what does ZQXMARKERQUESTION say about zebrafinch", "top_k": 5, "source_mentions": ["ZQXMARKERFILE_notes.txt"]}),
    );
    ask_all(
        json!({"mode": "sources", "query": "zebrafinch ZQXMARKERQUESTION", "top_k": 5, "source_mentions": ["ZQXMARKERFILE_notes.txt"]}),
    );
    ask_all(json!({"mode": "sql", "query": "x", "top_k": 5, "sql": "SELECT ZQXMARKERSQL FROM ZQXMARKERFILE_notes"}));
    // The events the node itself writes about the same things, with the markers in local fields,
    // and a tracing event of the relay crate carrying one.
    nodelog::event(
        Level::Warn,
        "file failed",
        &[
            nodelog::path("file", &data, "ZQXMARKERFILE_notes.txt"),
            local("error", "ZQXMARKERQUESTION"),
            stream("ms", 12),
        ],
    );
    tracing::warn!(target: "relay::retrieval", error = %"ZQXMARKERSQL ZQXMARKERFILE_notes", "relay: grant refused");
    nodelog::ready();

    let (lines, _) = buffer.since(0);
    let frames: String = lines.iter().map(|l| serde_json::to_string(l).unwrap()).collect::<Vec<_>>().join("\n");
    assert!(frames.contains("file failed") && frames.contains("ms=12"), "{frames}");
    assert!(frames.contains("relay: grant refused"), "{frames}");
    assert!(frames.contains("\"phase\":\"ready\""), "{frames}");
    for marker in ["ZQXMARKER", "notes.txt", &data.display().to_string()] {
        assert!(!frames.contains(marker), "{marker:?} reached the streamed lines:\n{frames}");
    }
}
