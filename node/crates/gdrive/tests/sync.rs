//! The sync end to end: planner, governor jobs, fake indexer and a fake cloud over HTTP.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use gdrive::{Aead, Indexer, Trigger};

const RECHECK: Trigger = Trigger { recheck_all: true, force: false };
const FORCE: Trigger = Trigger { recheck_all: false, force: true };
const PLAIN: Trigger = Trigger { recheck_all: false, force: false };

fn seed(rig: &Rig) {
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "doc body"));
    rig.cloud.put("s1", DriveFile::new("Budget", SHEET, "a,b\n1,2\n"));
    rig.cloud.put("p1", DriveFile::new("Deck", SLIDES, "slide text"));
    rig.cloud.put("f1", DriveFile::new("scan.pdf", PDF, "%PDF fake"));
    rig.cloud.put("f2", DriveFile::new("memo", DOCX, "docx bytes"));
    rig.cloud.put("g1", DriveFile::new("Dir", FOLDER, ""));
    rig.cloud.put("b1", DriveFile::new("blob", "application/x-weird", "???"));
}

const D1: &str = "d1/Meeting notes.txt";

#[test]
fn link_and_initial_sync() {
    let rig = Rig::new();
    seed(&rig);
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    let ix = &rig.indexer;
    assert_eq!(ix.rels(), ["d1/Meeting notes.txt", "f1/scan.pdf", "f2/memo.docx", "p1/Deck.txt", "s1/Budget.csv"]);
    assert_eq!(ix.content(D1).as_deref(), Some("doc body"));
    assert_eq!(ix.content("s1/Budget.csv").as_deref(), Some("a,b\n1,2\n"));
    assert_eq!(ix.row("g1/Dir"), Some(Row::Skipped("unsupported_google_type".into())));
    assert_eq!(ix.row("b1/blob"), Some(Row::Skipped("unknown_type".into())));
    // Not exported at all.
    assert_eq!(rig.cloud.exports_of("g1") + rig.cloud.exports_of("b1"), 0);
    // The reads' stat comes from the ledger row.
    assert_eq!(rig.stats.len(), 5);
    for rel in ix.rels() {
        let row_stat = ix.inner.lock().unwrap().ledger[&rel].0;
        assert_eq!(rig.stats.get(&rel), Some(row_stat));
    }
    let st = s.status();
    assert_eq!((st.state.as_str(), st.files, st.indexed, st.skipped, st.failed, st.pending), ("idle", 7, 5, 2, 0, 0));
    assert!(st.last_pass_unix.is_some());
    rig.assert_clean();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(rig.state_path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn edits_are_found_by_content_not_by_name() {
    let rig = Rig::new();
    seed(&rig);
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    let first = rig.cloud.exports_of("d1");

    // Changed in Drive, but nothing asks to look yet: the plain poll does not download.
    rig.cloud.set_content("d1", "edited body");
    rig.sync(&s, PLAIN);
    assert_eq!(rig.cloud.exports_of("d1"), first);
    assert_eq!(rig.indexer.content(D1).as_deref(), Some("doc body"));

    // A recheck downloads, sees different content and indexes it.
    rig.sync(&s, RECHECK);
    assert_eq!(rig.cloud.exports_of("d1"), first + 1);
    assert_eq!(rig.indexer.content(D1).as_deref(), Some("edited body"));
    assert_eq!(rig.stats.get(D1).unwrap().size, "edited body".len() as u64);
    assert_eq!(rig.indexer.count_ops(&format!("index {D1}")), 2);

    // Unchanged content costs a download and nothing else.
    rig.sync(&s, RECHECK);
    assert_eq!(rig.cloud.exports_of("d1"), first + 2);
    assert_eq!(rig.indexer.count_ops(&format!("index {D1}")), 2);
    rig.assert_clean();
}

#[test]
fn a_new_modified_time_makes_a_file_due_at_once() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "v1"));
    rig.cloud.with(|d| d.files.get_mut("d1").unwrap().modified_time = Some("t1".into()));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.sync(&s, PLAIN);
    assert_eq!(rig.cloud.exports_of("d1"), 1);
    rig.cloud.set_content("d1", "v2");
    rig.cloud.with(|d| d.files.get_mut("d1").unwrap().modified_time = Some("t2".into()));
    rig.sync(&s, PLAIN);
    assert_eq!(rig.cloud.exports_of("d1"), 2);
    assert_eq!(rig.indexer.content(D1).as_deref(), Some("v2"));
}

#[test]
fn new_files_are_added_on_the_next_pass() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "one"));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    assert_eq!(rig.indexer.rels(), [D1]);
    rig.cloud.put("d2", DriveFile::new("Second", DOC, "two"));
    rig.sync(&s, PLAIN);
    assert_eq!(rig.indexer.rels(), [D1, "d2/Second.txt"]);
    assert_eq!(rig.cloud.exports_of("d1"), 1, "the old file was not downloaded again");
}

#[test]
fn rename_indexes_the_new_path_first_then_removes_the_old() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "same text"));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.cloud.with(|d| d.files.get_mut("d1").unwrap().name = Some("Renamed".into()));
    rig.sync(&s, PLAIN);
    assert_eq!(rig.indexer.rels(), ["d1/Renamed.txt"]);
    let ops = rig.indexer.ops();
    let new = ops.iter().position(|o| o == "index d1/Renamed.txt").unwrap();
    let old = ops.iter().position(|o| o == &format!("remove {D1}")).unwrap();
    assert!(new < old, "{ops:?}");
    assert!(rig.stats.get(D1).is_none() && rig.stats.get("d1/Renamed.txt").is_some());
    assert_eq!(s.status().files, 1);
    rig.assert_clean();
}

#[test]
fn a_move_changes_nothing_the_node_can_see() {
    let rig = Rig::new();
    seed(&rig);
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    let before = rig.cloud.export_requests();
    let ops = rig.indexer.ops().len();
    rig.sync(&s, PLAIN);
    rig.sync(&s, PLAIN);
    assert_eq!(rig.cloud.export_requests(), before);
    assert_eq!(rig.indexer.ops().len(), ops);
}

#[test]
fn trashed_and_unregistered_files_are_removed() {
    let rig = Rig::new();
    seed(&rig);
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.cloud.with(|d| d.files.get_mut("d1").unwrap().trashed = true);
    rig.cloud.with(|d| d.files.get_mut("s1").unwrap().listed = false);
    rig.cloud.with(|d| d.files.get_mut("g1").unwrap().listed = false);
    rig.sync(&s, PLAIN);
    assert_eq!(rig.indexer.rels(), ["f1/scan.pdf", "f2/memo.docx", "p1/Deck.txt"]);
    assert!(rig.indexer.row(D1).is_none() && rig.indexer.row("g1/Dir").is_none());
    assert!(rig.stats.get(D1).is_none() && rig.stats.get("s1/Budget.csv").is_none());
    assert_eq!(s.status().files, 4);
    // A trashed file that stays listed is not exported again either.
    rig.sync(&s, RECHECK);
    assert_eq!(rig.cloud.exports_of("d1"), 1);
    rig.assert_clean();
}

#[test]
fn unlink_removes_everything() {
    let rig = Rig::new();
    seed(&rig);
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.cloud.with(|d| d.linked = false);
    rig.sync(&s, PLAIN);
    assert!(rig.indexer.rels().is_empty());
    assert!(rig.indexer.ledger().is_empty());
    assert!(rig.stats.is_empty());
    assert_eq!(s.status().files, 0);
    rig.assert_clean();
    // Linking again brings the files back.
    rig.cloud.with(|d| d.linked = true);
    rig.sync(&s, PLAIN);
    assert_eq!(rig.indexer.rels().len(), 5);
}

#[test]
fn an_indexed_file_google_refuses_is_removed_only_after_repeated_failures() {
    let rig = Rig::new();
    rig.cloud.put("a1", DriveFile::new("Lost", DOC, "will be lost"));
    rig.cloud.put("b2", DriveFile::new("Fine", DOC, "stays"));
    // Long per-file back-off: only the explicit rechecks below retry the file.
    let mut cfg = rig.config();
    cfg.backoff_base = Duration::from_secs(60);
    cfg.backoff_max = Duration::from_secs(60);
    let s = rig.start_with(cfg, state_cipher());
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.cloud.with(|d| d.files.get_mut("a1").unwrap().accessible = false);
    let lost = "a1/Lost.txt";
    for pass in 1..=2 {
        rig.sync(&s, RECHECK);
        assert_eq!(rig.indexer.row(lost), Some(Row::Indexed), "removed after {pass} failures");
        assert_eq!(rig.indexer.content(lost).as_deref(), Some("will be lost"));
    }
    rig.sync(&s, RECHECK);
    assert_eq!(rig.indexer.row(lost), Some(Row::Failed("drive: access_lost".into())));
    assert!(rig.indexer.content(lost).is_none());
    assert!(rig.stats.get(lost).is_none());
    assert_eq!(rig.indexer.content("b2/Fine.txt").as_deref(), Some("stays"));
    // Still listed: it keeps being retried with back-off, and comes back when access does.
    rig.cloud.with(|d| d.files.get_mut("a1").unwrap().accessible = true);
    wait_until("access restored", || {
        std::thread::sleep(Duration::from_millis(50));
        s.trigger(RECHECK);
        rig.indexer.row(lost) == Some(Row::Indexed)
    });
    rig.assert_clean();
}

#[test]
fn a_lone_failing_file_keeps_its_index() {
    let rig = Rig::new();
    rig.cloud.put("a1", DriveFile::new("Only", DOC, "kept"));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.cloud.with(|d| d.files.get_mut("a1").unwrap().accessible = false);
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(60));
        rig.sync(&s, RECHECK);
    }
    // Nothing else exports, so this may be the link rather than the file: no removal.
    assert!(rig.cloud.exports_of("a1") >= 4);
    assert_eq!(rig.indexer.row("a1/Only.txt"), Some(Row::Indexed));
    assert_eq!(rig.indexer.content("a1/Only.txt").as_deref(), Some("kept"));
}

#[test]
fn a_file_never_indexed_that_google_refuses_is_a_failed_row() {
    let rig = Rig::new();
    let mut f = DriveFile::new("Shared", DOC, "x");
    f.accessible = false;
    rig.cloud.put("a1", f);
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    assert_eq!(rig.indexer.row("a1/Shared.txt"), Some(Row::Failed("drive: export_failed (will retry)".into())));
    assert_eq!(s.status().failed, 1);
    rig.cloud.with(|d| d.files.get_mut("a1").unwrap().accessible = true);
    wait_until("retry succeeds", || {
        s.trigger(PLAIN);
        std::thread::sleep(Duration::from_millis(20));
        rig.indexer.row("a1/Shared.txt") == Some(Row::Indexed)
    });
}

#[test]
fn rate_limits_and_outages_back_the_pass_off_and_then_succeed() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "text"));
    rig.cloud.with(|d| {
        d.synced_faults.push_back(Fault::Unavailable);
        d.export_faults.extend([
            Fault::RateLimited(None),
            Fault::RateLimited(None),
            Fault::Unavailable,
            Fault::RefreshFailed,
        ]);
    });
    let s = rig.start();
    wait_until("indexed after back-offs", || rig.indexer.content(D1).is_some());
    assert_eq!(rig.cloud.exports_of("d1"), 5, "four refusals, then the file");
    assert_eq!(rig.cloud.with(|d| d.synced_requests()), 6, "a list per pass: one refused, five served");
    assert!(s.wait_idle(Duration::from_secs(20)));
    assert_eq!(s.status().state, "idle");
    assert_eq!(s.status().last_error.as_deref(), Some("refresh_failed"));
    rig.assert_clean();
}

#[test]
fn retry_after_is_honoured() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "text"));
    rig.cloud.with(|d| d.export_faults.push_back(Fault::RateLimited(Some(1))));
    let _s = rig.start();
    wait_until("indexed", || rig.indexer.content(D1).is_some());
    let times: Vec<_> =
        rig.cloud.with(|d| d.requests.iter().filter(|r| r.path.ends_with("/export")).map(|r| r.at).collect());
    assert_eq!(times.len(), 2);
    assert!(times[1] - times[0] >= Duration::from_millis(990), "{:?}", times[1] - times[0]);
}

#[test]
fn backoff_waits_are_jittered_and_bounded() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "text"));
    rig.cloud.with(|d| d.export_faults.extend(std::iter::repeat_n(Fault::Unavailable, 6)));
    let mut cfg = rig.config();
    cfg.backoff_base = Duration::from_millis(20);
    cfg.backoff_max = Duration::from_millis(80);
    cfg.rng = Arc::new(|| 1.0); // the longest wait the jitter allows
    let _s = rig.start_with(cfg, state_cipher());
    wait_until("indexed", || rig.indexer.content(D1).is_some());
    let times: Vec<_> =
        rig.cloud.with(|d| d.requests.iter().filter(|r| r.path.ends_with("/export")).map(|r| r.at).collect());
    assert_eq!(times.len(), 7);
    let gaps: Vec<Duration> = times.windows(2).map(|w| w[1] - w[0]).collect();
    // Ceilings 20, 40, 80, 80, 80, 80 ms; passes add a little overhead, never a minute.
    for (gap, ceiling) in gaps.iter().zip([20u64, 40, 80, 80, 80, 80]) {
        assert!(*gap + Duration::from_millis(5) >= Duration::from_millis(ceiling), "{gap:?} < {ceiling}");
        assert!(*gap < Duration::from_millis(ceiling + 400), "{gap:?} way over {ceiling}");
    }
}

#[test]
fn a_failed_listing_removes_nothing_and_recovers() {
    let rig = Rig::new();
    seed(&rig);
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.cloud.with(|d| d.synced_faults.extend([Fault::Unavailable, Fault::RateLimited(None)]));
    s.trigger(PLAIN);
    wait_until("both failures served", || rig.cloud.with(|d| d.synced_faults.is_empty()));
    assert_eq!(rig.indexer.rels().len(), 5);
    rig.cloud.put("d9", DriveFile::new("Late", DOC, "late"));
    wait_until("the retry lists again", || rig.indexer.content("d9/Late.txt").is_some());
    assert_eq!(rig.indexer.rels().len(), 6);
}

#[test]
fn reauth_required_keeps_data_marks_unindexed_files_and_recovers() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "text"));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.cloud.put("d2", DriveFile::new("Second", DOC, "two"));
    rig.cloud.with(|d| d.reauth = true);
    rig.sync(&s, PLAIN);
    assert_eq!(rig.indexer.content(D1).as_deref(), Some("text"), "indexed data is kept");
    assert_eq!(rig.indexer.row("d2/Second.txt"), Some(Row::Failed("drive: reauth_required".into())));
    let st = s.status();
    assert_eq!(st.state, "reauth_required");
    assert_eq!(st.last_error.as_deref(), Some("reauth_required"));
    // A pass tries again, and one that works clears it.
    rig.cloud.with(|d| d.reauth = false);
    rig.sync(&s, PLAIN);
    assert_eq!(rig.indexer.content("d2/Second.txt").as_deref(), Some("two"));
    assert_eq!(s.status().state, "idle");
    rig.assert_clean();
}

#[test]
fn not_linked_and_refused_stop_the_pass_and_keep_what_is_indexed() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "text"));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.cloud.put("d2", DriveFile::new("Second", DOC, "two"));

    rig.cloud.with(|d| d.export_faults.push_back(Fault::NotLinked));
    rig.sync(&s, PLAIN);
    assert_eq!(s.status().state, "not_linked");
    assert_eq!(rig.indexer.content(D1).as_deref(), Some("text"));
    assert!(rig.indexer.content("d2/Second.txt").is_none());
    rig.sync(&s, PLAIN);
    assert_eq!(s.status().state, "idle");
    assert_eq!(rig.indexer.content("d2/Second.txt").as_deref(), Some("two"));

    rig.cloud.with(|d| d.synced_faults.push_back(Fault::Forbidden));
    rig.sync(&s, PLAIN);
    assert_eq!(s.status().state, "refused");
    assert_eq!(rig.indexer.rels().len(), 2);
    rig.sync(&s, PLAIN);
    assert_eq!(s.status().state, "idle");
}

#[test]
fn files_over_the_cap_are_skipped_and_leave_nothing_behind() {
    let rig = Rig::new();
    *rig.indexer.max.lock().unwrap() = Some(100);
    rig.cloud.put("big", DriveFile::new("Huge", DOC, &"x".repeat(1000)));
    rig.cloud.put("small", DriveFile::new("Tiny", DOC, "ok"));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    assert_eq!(rig.indexer.row("big/Huge.txt"), Some(Row::Skipped("too_large".into())));
    assert!(rig.indexer.content("big/Huge.txt").is_none());
    assert_eq!(rig.indexer.content("small/Tiny.txt").as_deref(), Some("ok"));
    assert!(rig.stats.get("big/Huge.txt").is_none());
    assert_eq!(s.status().skipped, 1);
    rig.assert_clean();
    // It is not downloaded again until asked.
    let n = rig.cloud.exports_of("big");
    rig.sync(&s, PLAIN);
    assert_eq!(rig.cloud.exports_of("big"), n);
    // A file that grows past the cap loses its index.
    rig.cloud.set_content("small", &"y".repeat(500));
    rig.sync(&s, RECHECK);
    assert_eq!(rig.indexer.row("small/Tiny.txt"), Some(Row::Skipped("too_large".into())));
    assert!(rig.indexer.content("small/Tiny.txt").is_none());
    rig.assert_clean();
}

#[test]
fn stopping_mid_sync_and_restarting_continues_where_it_left_off() {
    let rig = Rig::new();
    for (id, name) in [("a1", "Alpha"), ("b2", "Beta"), ("c3", "Gamma")] {
        rig.cloud.put(id, DriveFile::new(name, DOC, name));
    }
    let mut cfg = rig.config();
    cfg.max_in_flight = 1;
    *rig.indexer.block.lock().unwrap() = Some("b2/".into());
    let s = rig.start_with(cfg.clone(), state_cipher());
    wait_until("beta is being indexed", || rig.indexer.entered.load(Ordering::SeqCst));
    let stopper = {
        let s = s.clone();
        std::thread::spawn(move || s.stop())
    };
    std::thread::sleep(Duration::from_millis(60));
    rig.indexer.released.store(true, Ordering::SeqCst);
    stopper.join().unwrap();
    s.stop(); // idempotent
    assert_eq!(s.status().state, "stopped");
    assert_eq!(rig.cloud.exports_of("c3"), 0, "the third file was never started");
    assert_eq!(rig.indexer.rels(), ["a1/Alpha.txt", "b2/Beta.txt"]);
    rig.assert_clean();

    *rig.indexer.block.lock().unwrap() = None;
    let s2 = rig.start_with(cfg, state_cipher());
    assert!(s2.wait_idle(Duration::from_secs(20)));
    assert_eq!(rig.indexer.rels().len(), 3);
    for id in ["a1", "b2", "c3"] {
        assert_eq!(rig.cloud.exports_of(id), 1, "{id} downloaded once in total");
    }
    assert_eq!(s2.status().indexed, 3);
    rig.assert_clean();
}

#[test]
fn state_is_sealed_and_a_wrong_key_starts_empty_and_cleans_the_ledger() {
    let rig = Rig::new();
    seed(&rig);
    let key = [9u8; 32];
    let s = rig.start_with(rig.config(), Box::new(Aead::new(key)));
    assert!(s.wait_idle(Duration::from_secs(20)));
    s.stop();
    let raw = std::fs::read(rig.state_path()).unwrap();
    assert!(raw.starts_with(b"SWGD\x01"));
    assert!(!raw.windows(7).any(|w| w == b"Meeting"), "a file name is readable in the state");

    // Same key: the state is read, nothing is downloaded.
    let before = rig.cloud.export_requests();
    let s = rig.start_with(rig.config(), Box::new(Aead::new(key)));
    assert!(s.wait_idle(Duration::from_secs(20)));
    assert_eq!(rig.cloud.export_requests(), before);
    assert_eq!(s.status().indexed, 5);
    s.stop();

    // Wrong key: unreadable, so empty; the ledger rows it does not know are removed and every
    // file is exported again.
    let ops_before = rig.indexer.ops().len();
    let s = rig.start_with(rig.config(), Box::new(Aead::new([1u8; 32])));
    assert!(s.wait_idle(Duration::from_secs(20)));
    assert_eq!(rig.cloud.export_requests(), before + 5);
    let ops = rig.indexer.ops()[ops_before..].to_vec();
    let removes = ops.iter().filter(|o| o.starts_with("remove ")).count();
    assert_eq!(removes, 7, "every old ledger row (5 indexed, 2 skipped) was removed: {ops:?}");
    assert_eq!(rig.indexer.rels().len(), 5);
    assert_eq!(s.status().indexed, 5);
    assert!(rig.all_logs().contains("unreadable"));
    rig.assert_clean();
}

#[test]
fn startup_reconciles_state_and_ledger() {
    let rig = Rig::new();
    seed(&rig);
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    s.stop();
    {
        let mut i = rig.indexer.inner.lock().unwrap();
        // The index lost one file and holds a row the state never heard of.
        i.ledger.remove("s1/Budget.csv");
        i.content.remove("s1/Budget.csv");
        i.ledger.insert("zz/orphan.txt".into(), (gdrive::Stat { size: 1, mtime_ns: 1 }, Row::Indexed));
        i.content.insert("zz/orphan.txt".into(), b"o".to_vec());
    }
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    assert!(rig.indexer.content("zz/orphan.txt").is_none());
    assert_eq!(rig.indexer.content("s1/Budget.csv").as_deref(), Some("a,b\n1,2\n"));
    assert_eq!(rig.cloud.exports_of("s1"), 2);
    assert_eq!(rig.cloud.exports_of("d1"), 1);
    assert_eq!(rig.stats.len(), 5);
    assert!(rig.stats.get("zz/orphan.txt").is_none());
    rig.assert_clean();
}

#[test]
fn leftover_staging_files_are_wiped_at_start() {
    let rig = Rig::new();
    let stale = rig.dir.path().join(".gdrive_cache/old1");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("half.txt"), "partial download").unwrap();
    std::fs::write(rig.dir.path().join(".gdrive_cache/stray"), "x").unwrap();
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.assert_clean();
}

#[test]
fn every_request_carries_its_own_fresh_valid_token() {
    let rig = Rig::new();
    seed(&rig);
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    for _ in 0..3 {
        rig.sync(&s, RECHECK);
    }
    let tokens = rig.cloud.tokens();
    assert!(tokens.len() > 20, "{}", tokens.len());
    assert_eq!(tokens.iter().collect::<std::collections::HashSet<_>>().len(), tokens.len());
    // The fake checks signature, audience, identity and single use: all were accepted.
    rig.cloud.with(|d| assert!(d.requests.iter().all(|r| r.status == 200), "a token was refused"));
}

#[test]
fn logs_hold_ids_and_kinds_but_no_names_content_urls_or_tokens() {
    let rig = Rig::new();
    let name = "MARKERNAME93f1 plan";
    rig.cloud.put("d1", DriveFile::new(name, DOC, "MARKERBODY77ab first"));
    rig.cloud.put("d2", DriveFile::new("MARKERNAME93f1 gone.pdf", PDF, "MARKERBODY77ab second"));
    rig.cloud.put("d3", DriveFile::new("MARKERNAME93f1 locked", DOC, "MARKERBODY77ab third"));
    rig.cloud.with(|d| {
        d.files.get_mut("d3").unwrap().accessible = false;
        d.export_faults.extend([Fault::Unavailable, Fault::RateLimited(None), Fault::RefreshFailed]);
    });
    let s = rig.start();
    wait_until("indexed after faults", || rig.indexer.rels().len() == 2);
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.sync(&s, RECHECK);
    *rig.indexer.max.lock().unwrap() = Some(5);
    rig.cloud.with(|d| d.files.get_mut("d1").unwrap().trashed = true);
    rig.sync(&s, RECHECK);
    s.stop();
    let logs = rig.all_logs();
    assert!(logs.len() > 100, "the log should say something: {logs}");
    for forbidden in ["MARKER", "Bearer", "http", "127.0.0.1", "eyJ", "Authorization", "authorization"] {
        assert!(!logs.contains(forbidden), "{forbidden:?} in the log:\n{logs}");
    }
    for token in rig.cloud.tokens() {
        assert!(!logs.contains(&token));
    }
    // And not in the state's status text either.
    let status = serde_json::to_string(&s.status()).unwrap();
    assert!(!status.contains("MARKER"));
}

#[test]
fn trigger_force_indexes_unchanged_content_again() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "text"));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    rig.sync(&s, FORCE);
    assert_eq!(rig.indexer.count_ops(&format!("index {D1} force")), 1);
    assert_eq!(rig.cloud.exports_of("d1"), 2);
}

#[test]
fn reexamine_exports_and_indexes_with_force_and_reports_done() {
    let rig = Rig::new();
    seed(&rig);
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    let done = Arc::new(AtomicUsize::new(0));
    let cb: gdrive::sync::OnDone = {
        let done = done.clone();
        Arc::new(move || {
            done.fetch_add(1, Ordering::SeqCst);
        })
    };
    s.reexamine(vec![D1.into(), "f1/scan.pdf".into(), "nope/unknown.txt".into()], Some(cb));
    wait_until("three callbacks", || done.load(Ordering::SeqCst) == 3);
    assert!(s.wait_idle(Duration::from_secs(20)));
    assert_eq!(done.load(Ordering::SeqCst), 3, "exactly once per path");
    assert_eq!(rig.indexer.count_ops(&format!("index {D1} force")), 1);
    assert_eq!(rig.indexer.count_ops("index f1/scan.pdf force"), 1);
    assert_eq!(rig.cloud.exports_of("d1"), 2);
    assert_eq!(rig.cloud.exports_of("s1"), 1, "other files are not touched");
    rig.assert_clean();
}

#[test]
fn unusable_ids_are_ignored_and_hostile_names_stay_inside_the_root() {
    let rig = Rig::new();
    rig.cloud.put("../evil", DriveFile::new("x", PDF, "evil"));
    rig.cloud.put("a b", DriveFile::new("x", PDF, "evil"));
    rig.cloud.put("n1", DriveFile::new("../../etc/passwd", "text/plain", "harmless"));
    rig.cloud.put("n2", DriveFile::new("..", "text/plain", "dots"));
    let s = rig.start();
    assert!(s.wait_idle(Duration::from_secs(20)));
    assert_eq!(
        rig.cloud.with(|d| d.requests.iter().filter(|r| r.path.contains("evil") || r.path.contains("a%20b")).count()),
        0
    );
    let rels = rig.indexer.rels();
    assert_eq!(rels.len(), 2, "{rels:?}");
    for rel in &rels {
        assert_eq!(rel.matches('/').count(), 1, "{rel}");
        assert!(!rel.contains('\\'));
    }
    assert!(rels.contains(&"n2/n2.txt".to_string()), "{rels:?}");
    assert!(rig.all_logs().contains("ignored 2"));
    assert!(!rig.dir.path().join("evil").exists() && !rig.dir.path().join("etc").exists());
    rig.assert_clean();
}

#[test]
fn drop_stops_the_planner() {
    let rig = Rig::new();
    seed(&rig);
    {
        let s = rig.start();
        assert!(s.wait_idle(Duration::from_secs(20)));
    }
    let n = rig.cloud.with(|d| d.requests.len());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.cloud.with(|d| d.requests.len()), n);
}

#[test]
fn polling_runs_passes_on_its_own() {
    let rig = Rig::new();
    rig.cloud.put("d1", DriveFile::new("Meeting notes", DOC, "text"));
    let mut cfg = rig.config();
    cfg.poll = Duration::from_millis(60);
    let _s = rig.start_with(cfg, state_cipher());
    wait_until("several list calls", || rig.cloud.with(|d| d.synced_requests()) >= 4);
    assert_eq!(rig.cloud.exports_of("d1"), 1);
    rig.cloud.put("d2", DriveFile::new("Second", DOC, "two"));
    wait_until("the new file appears by itself", || rig.indexer.content("d2/Second.txt").is_some());
}
