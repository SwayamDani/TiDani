//! The Drive sync's calls are exactly the egress manifest's `gdrive_*` entries
//! (`node/egress-manifest.json`), the node never calls Google itself, and the state it keeps on
//! disk is sealed.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use common::*;
use serde_json::Value;

fn manifest() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../egress-manifest.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The manifest's Drive entries: `(path pattern, entry)`, `{SWARM_SERVER_URL}` stripped.
fn drive_entries(m: &Value) -> Vec<(String, Value)> {
    m["unasked"]
        .as_array()
        .unwrap()
        .iter()
        .chain(m["asked"].as_array().unwrap())
        .filter(|e| e["id"].as_str().is_some_and(|id| id.starts_with("gdrive_")))
        .map(|e| {
            assert_eq!(e["channel"], "http");
            let name = e["name"].as_str().unwrap();
            let path =
                name.strip_prefix("GET {SWARM_SERVER_URL}").unwrap_or_else(|| panic!("a Drive entry named {name}"));
            (path.to_string(), e.clone())
        })
        .collect()
}

/// A request path in the manifest's notation: the file id becomes `{file_id}`.
fn pattern(path: &str) -> String {
    match path.strip_prefix("/connectors/gdrive/oauth/files/").and_then(|p| p.strip_suffix("/export")) {
        Some(id) => {
            assert!(
                !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
                "file id {id}"
            );
            "/connectors/gdrive/oauth/files/{file_id}/export".into()
        }
        None => path.to_string(),
    }
}

fn claims(token: &str) -> BTreeSet<String> {
    let payload = token.split('.').nth(1).expect("a compact JWT");
    let v: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
    assert_eq!(v["aud"], "swarm-node-api");
    v.as_object().unwrap().keys().cloned().collect()
}

#[test]
fn the_drive_calls_are_the_manifests() {
    let m = manifest();
    let entries = drive_entries(&m);
    assert_eq!(entries.len(), 2, "gdrive_synced and gdrive_export");

    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "doc body"));
    rig.cloud.put("s1", DriveFile::new("Budget", SHEET, "a,b\n1,2\n"));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    let requests = rig.cloud.with(|d| d.requests.clone());

    // Both ways: every call made is listed, every listed call was made.
    let made: BTreeSet<String> = requests.iter().map(|r| pattern(&r.path)).collect();
    let listed: BTreeSet<String> = entries.iter().map(|(p, _)| p.clone()).collect();
    assert_eq!(made, listed, "the Drive calls made are the manifest's");

    for r in &requests {
        assert!(!r.path.contains('?'), "no query: {}", r.path);
        let (_, entry) = entries.iter().find(|(p, _)| *p == pattern(&r.path)).unwrap();
        let want: BTreeSet<String> =
            entry["claims"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_string()).collect();
        assert_eq!(claims(&r.token), want, "token claims of {}", entry["id"]);
        let fields: BTreeSet<&str> =
            entry["fields"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert!(fields.contains("header:Authorization"));
        assert!(
            fields.iter().all(|f| f.starts_with("header:") || f.starts_with("path:")),
            "no body is listed, none is sent"
        );
    }
    // A fresh token per call.
    let tokens: BTreeSet<&str> = requests.iter().map(|r| r.token.as_str()).collect();
    assert_eq!(tokens.len(), requests.len());
}

#[test]
fn the_state_on_disk_is_sealed() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "doc body"));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    let raw = std::fs::read(rig.state_path()).unwrap();
    assert!(raw.starts_with(b"SWGD\x01"));
    for needle in [&b"Meeting notes"[..], b"d1", b"\"entries\"", b"doc body"] {
        assert!(
            !raw.windows(needle.len()).any(|w| w == needle),
            "{:?} in the state file",
            String::from_utf8_lossy(needle)
        );
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn the_drive_crate_calls_no_google_host() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    assert!(files.len() >= 5, "the scan found the sources");
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap().to_ascii_lowercase();
        for host in ["googleapis.com", "accounts.google.com", "google.com/"] {
            assert!(!text.contains(host), "{} names {host}: the node talks to the cloud only", f.display());
        }
    }
    // Only api.rs makes HTTP calls (the two entries above), and only GETs to the cloud's base URL.
    let callers: BTreeSet<String> = files
        .iter()
        .filter(|p| std::fs::read_to_string(p).unwrap().contains("reqwest::"))
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(callers, BTreeSet::from(["api.rs".to_string()]), "a new HTTP caller needs a manifest entry");
    let api = std::fs::read_to_string(src.join("api.rs")).unwrap();
    for verb in [".post(", ".put(", ".delete(", ".patch(", ".request("] {
        assert!(!api.contains(verb), "api.rs uses {verb}");
    }
    let connectors = files.iter().filter(|p| {
        let t = std::fs::read_to_string(p).unwrap();
        t.contains("TcpStream::connect") || t.contains("UdpSocket") || t.contains("connect_async")
    });
    assert_eq!(connectors.count(), 0);
}
