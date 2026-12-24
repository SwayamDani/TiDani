//! `HttpCloud` against the fake cloud: how responses classify, tokens, paths, caps.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::HashSet;
use std::time::Duration;

use common::*;
use gdrive::{ApiError, CloudApi, HttpCloud};
use relay::clock::SystemClock;

fn client(cloud: &FakeCloud) -> HttpCloud {
    HttpCloud::new(&cloud.url(), device_key(), SystemClock::shared()).unwrap()
}

#[test]
fn synced_lists_files_and_every_request_has_a_fresh_valid_token() {
    let cloud = FakeCloud::start();
    cloud.put("a", DriveFile::new("A", DOC, "x"));
    let mut trashed = DriveFile::new("T", DOC, "x");
    trashed.trashed = true;
    trashed.modified_time = Some("2026-01-01T00:00:00Z".into());
    cloud.put("t", trashed);
    let api = client(&cloud);
    let list = api.synced().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].id, "a");
    assert_eq!(list[0].name.as_deref(), Some("A"));
    assert!(list[1].trashed);
    assert_eq!(list[1].modified_time.as_deref(), Some("2026-01-01T00:00:00Z"));
    for _ in 0..5 {
        api.synced().unwrap();
    }
    let tokens = cloud.tokens();
    assert_eq!(tokens.len(), 6, "one list call plus five");
    assert_eq!(tokens.iter().collect::<HashSet<_>>().len(), 6, "a token was reused");
    cloud.with(|d| assert!(d.requests.iter().all(|r| r.status == 200)));
}

#[test]
fn a_replayed_token_is_refused_by_the_cloud() {
    let cloud = FakeCloud::start();
    let key = device_key();
    let token = key.fresh(relay::connect::API_AUDIENCE, SystemClock::shared().unix()).unwrap();
    let http = reqwest::blocking::Client::new();
    let get = || {
        http.get(format!("{}/connectors/gdrive/oauth/synced", cloud.url()))
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(get(), 200);
    assert_eq!(get(), 403);
}

#[test]
fn export_streams_content_with_hash_and_size() {
    let cloud = FakeCloud::start();
    cloud.put("a", DriveFile::new("A", DOC, "hello drive"));
    let mut out = Vec::new();
    let d = client(&cloud).export("a", None, &mut out).unwrap();
    assert_eq!(out, b"hello drive");
    assert_eq!(d.bytes, 11);
    let expected = ring::digest::digest(&ring::digest::SHA256, b"hello drive");
    assert_eq!(d.sha256.as_slice(), expected.as_ref());
    assert_eq!(d.hex().len(), 64);
}

#[test]
fn export_over_the_cap_is_too_large_and_writes_nothing() {
    let cloud = FakeCloud::start();
    cloud.put("a", DriveFile::new("A", DOC, &"x".repeat(5000)));
    let mut out = Vec::new();
    assert_eq!(client(&cloud).export("a", Some(100), &mut out), Err(ApiError::TooLarge));
    assert!(out.is_empty());
    assert!(client(&cloud).export("a", Some(5000), &mut out).is_ok());
}

#[test]
fn file_ids_are_percent_encoded_in_the_path() {
    let cloud = FakeCloud::start();
    let _ = client(&cloud).export("a/b?c", None, &mut Vec::new());
    let path = cloud.with(|d| d.requests[0].path.clone());
    assert_eq!(path, "/connectors/gdrive/oauth/files/a%2Fb%3Fc/export");
}

#[test]
fn statuses_classify_by_code_and_detail() {
    let cloud = FakeCloud::start();
    cloud.put("a", DriveFile::new("A", DOC, "x"));
    let api = client(&cloud);
    let export = |f: Fault| {
        cloud.with(|d| d.export_faults.push_back(f));
        api.export("a", None, &mut Vec::new()).unwrap_err()
    };
    assert_eq!(
        export(Fault::RateLimited(Some(3))),
        ApiError::RateLimited { retry_after: Some(Duration::from_secs(3)) }
    );
    assert_eq!(export(Fault::RateLimited(None)), ApiError::RateLimited { retry_after: None });
    assert_eq!(export(Fault::Unavailable), ApiError::Unavailable { status: 503 });
    assert_eq!(export(Fault::DriveFailed), ApiError::ExportFailed);
    assert_eq!(export(Fault::RefreshFailed), ApiError::RefreshFailed);
    assert_eq!(export(Fault::Reauth), ApiError::ReauthRequired);
    assert_eq!(export(Fault::NotLinked), ApiError::NotLinked);
    assert_eq!(export(Fault::Forbidden), ApiError::Refused);
    cloud.with(|d| d.synced_faults.push_back(Fault::Forbidden));
    assert_eq!(api.synced().unwrap_err(), ApiError::Refused);
    // Google collapsed a missing file into the same answer.
    assert_eq!(api.export("nope", None, &mut Vec::new()).unwrap_err(), ApiError::ExportFailed);
}

#[test]
fn unreachable_cloud_is_a_network_error_and_texts_leak_nothing() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let url = format!("http://127.0.0.1:{port}/secret-path");
    let api = HttpCloud::new(&url, device_key(), SystemClock::shared()).unwrap();
    let err = api.synced().unwrap_err();
    assert_eq!(err, ApiError::Network);
    let text = format!("{err} {err:?} {api:?}");
    assert!(!text.contains("Bearer") && !text.contains("eyJ"), "{text}");
    assert!(!format!("{err} {err:?}").contains("127.0.0.1"));
    // Debug of the client prints only the server URL.
    assert_eq!(format!("{api:?}"), format!("HttpCloud {{ server: {url:?} }}"));
}
