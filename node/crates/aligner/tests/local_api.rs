//! The local API: `/egress` (read, partial update, persistence, live effect) and `/search`
//! results in the off-device path form.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

mod common;

use std::io::{Read, Write};

use aligner::api::{self, App, AtRest};
use aligner::paths::Home;
use common::*;
use serde_json::{json, Value};

const TOKEN: &str = "test-token";

/// One request over a plain TCP connection: (status, body as JSON).
fn http(port: u16, method: &str, path: &str, token: Option<&str>, body: Option<&Value>) -> (u16, Value) {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let payload = body.map(Value::to_string).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    if let Some(t) = token {
        req.push_str(&format!("X-Admin-Token: {t}\r\n"));
    }
    if body.is_some() {
        req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", payload.len()));
    }
    req.push_str("\r\n");
    req.push_str(&payload);
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status = raw.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn egress_settings_are_read_changed_saved_and_live_and_search_paths_are_off_device() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data").join("proj");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("notes.txt"), "The harbour ledger names the zebrafinch.\n").unwrap();
    let node = open(&home);
    node.registry.add(&data).unwrap();
    let ing = index_all(&node);
    let controls = node.egress.clone();
    let app =
        App::new(node.clone(), ing.clone(), TOKEN.into(), None, None, AtRest { key_store: "file", from_agent: false });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, api::router(app)).await;
    });

    let file = aligner::egress::file(&Home::at(&home));
    tokio::task::spawn_blocking(move || {
        // Needs the admin token.
        assert_eq!(http(port, "GET", "/egress", None, None).0, 401);
        assert_eq!(http(port, "PUT", "/egress", Some("wrong"), Some(&json!({"log_watch": true}))).0, 401);
        assert!(!file.exists());

        // The defaults: stats, profile and Bloom filters on, log watching off.
        let (st, v) = http(port, "GET", "/egress", Some(TOKEN), None);
        assert_eq!((st, v), (200, json!({"stats": true, "profile": true, "bloom": true, "log_watch": false})));

        // A partial update, live at once and saved owner-only.
        let (st, v) = http(port, "PUT", "/egress", Some(TOKEN), Some(&json!({"log_watch": true})));
        assert_eq!((st, v), (200, json!({"stats": true, "profile": true, "bloom": true, "log_watch": true})));
        assert!(controls.get().log_watch);
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved, json!({"stats": true, "profile": true, "bloom": true, "log_watch": true}));
        assert!(secrets::perms::is_private(&file).unwrap());
        let (_, v) = http(port, "PUT", "/egress", Some(TOKEN), Some(&json!({"stats": false})));
        assert_eq!(v, json!({"stats": false, "profile": true, "bloom": true, "log_watch": true}));
        assert!(!controls.get().stats && controls.get().log_watch, "the earlier change is kept");
        // An unknown key or a non-boolean is refused and changes nothing.
        assert_ne!(http(port, "PUT", "/egress", Some(TOKEN), Some(&json!({"unknown": true}))).0, 200);
        assert_ne!(http(port, "PUT", "/egress", Some(TOKEN), Some(&json!({"log_watch": "yes"}))).0, 200);
        assert_eq!(
            http(port, "GET", "/egress", Some(TOKEN), None).1,
            json!({"stats": false, "profile": true, "bloom": true, "log_watch": true})
        );
        // A restart reads what was saved.
        let restarted: relay::egress::Egress = aligner::egress::load(&Home::at(file.parent().unwrap())).into();
        assert_eq!(restarted, controls.get());

        // /search: sources leave in `<root name>/<path>` form, never absolute.
        let (st, v) = http(port, "GET", "/search?q=zebrafinch&type=keyword&verticals=text&level=ZZ", Some(TOKEN), None);
        assert_eq!(st, 200, "{v}");
        let sources: Vec<&str> =
            v["results"].as_array().unwrap().iter().map(|r| r["source"].as_str().unwrap()).collect();
        assert_eq!(sources, vec!["proj/notes.txt"], "{v}");
        let (_, v) = http(port, "GET", "/search?q=zebrafinch&type=keyword&verticals=text&level=ZZ", Some(TOKEN), None);
        assert!(!v.to_string().contains(&std::env::temp_dir().display().to_string()));
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_reports_index_size_per_part_and_per_file_class() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data").join("proj");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("notes.txt"), "The harbour ledger names the zebrafinch.\n").unwrap();
    std::fs::write(data.join("tool.py"), "def harbour_ledger():\n    return 'zebrafinch'\n").unwrap();
    let node = open(&home);
    node.registry.add(&data).unwrap();
    let ing = index_all(&node);
    let app = App::new(node, ing, TOKEN.into(), None, None, AtRest { key_store: "file", from_agent: false });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, api::router(app)).await;
    });
    tokio::task::spawn_blocking(move || {
        // /health needs no token.
        let (st, v) = http(port, "GET", "/health?fresh=true", Some(TOKEN), None);
        assert_eq!(st, 200, "{v}");
        let r = &v["size_report"];
        assert!(r["parts"]["keyword"].as_u64().unwrap() > 0, "{r}");
        assert!(r["parts"]["chunks"].as_u64().unwrap() > 0, "{r}");
        assert_eq!(
            r["total_bytes"].as_u64().unwrap(),
            r["parts"].as_object().unwrap().values().map(|x| x.as_u64().unwrap()).sum::<u64>()
        );
        assert_eq!(r["classes"]["prose"]["files"], 1, "{r}");
        assert_eq!(r["classes"]["code"]["files"], 1, "{r}");
        assert!(r["classes"]["code"]["est_index_bytes"].as_u64().unwrap() > 0);
        assert_eq!(v["chunk_count"], r["chunks"]);
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_health_never_scans_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data").join("proj");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("notes.txt"), "The harbour ledger names the zebrafinch.\n").unwrap();
    let node = open(&home);
    node.registry.add(&data).unwrap();
    let ing = index_all(&node);
    let app = App::new(node, ing, TOKEN.into(), None, None, AtRest { key_store: "file", from_agent: false });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, api::router(app)).await;
    });
    tokio::task::spawn_blocking(move || {
        // ?fresh=true without the admin token (or with a wrong one) does not scan either.
        for tok in [None, Some("wrong")] {
            let (st, v) = http(port, "GET", "/health?fresh=true", tok, None);
            assert_eq!(st, 200, "{v}");
            assert!(v["size_report"].is_null(), "{v}");
        }
        // A new App has no report, and a plain /health does not compute one (however often it is polled).
        for _ in 0..2 {
            let (st, v) = http(port, "GET", "/health", None, None);
            assert_eq!(st, 200, "{v}");
            assert!(v["size_report"].is_null(), "{v}");
        }
        // ?fresh=true computes it; a later plain call returns that cached report.
        let (_, fresh) = http(port, "GET", "/health?fresh=true", Some(TOKEN), None);
        assert!(fresh["size_report"]["total_bytes"].as_u64().unwrap() > 0, "{fresh}");
        let (_, plain) = http(port, "GET", "/health", None, None);
        assert_eq!(plain["size_report"], fresh["size_report"]);
        // A second fresh call inside the interval gets the cached report (older, not recomputed).
        std::thread::sleep(std::time::Duration::from_millis(60));
        let (_, again) = http(port, "GET", "/health?fresh=true", Some(TOKEN), None);
        assert_eq!(again["size_report"], fresh["size_report"]);
        assert!(again["size_report_age_s"].as_f64().unwrap() >= 0.05, "{again}");
    })
    .await
    .unwrap();
}
