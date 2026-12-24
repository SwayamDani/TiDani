#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::json;

use super::*;
use crate::clock::SystemClock;

fn entry(path: &str, level: &str) -> Value {
    json!({"path": path, "level": level, "path_kind": "file", "line_start": 0, "line_end": 0})
}

fn ranged(path: &str, level: &str, start: i64, end: i64) -> Value {
    json!({"path": path, "level": level, "path_kind": "file", "line_start": start, "line_end": end})
}

fn prefix(path: &str, level: &str) -> Value {
    json!({"path": path, "level": level, "path_kind": "prefix", "line_start": 0, "line_end": 0})
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

// ---------------------------------------------------------------------------------------
// entries_to_manifest (TestEntriesToManifest)
// ---------------------------------------------------------------------------------------

#[test]
fn whole_file_rule() {
    assert_eq!(entries_to_manifest(&[entry("docs/a.txt", "B")]).unwrap(), obj(json!({"docs/a.txt": "B"})));
}

#[test]
fn line_range_rule() {
    let got = entries_to_manifest(&[ranged("f.txt", "B", 1, 40), ranged("f.txt", "ZZ", 41, 90)]).unwrap();
    assert_eq!(got, obj(json!({"f.txt": {"1-40": "B", "41-90": "ZZ"}})));
}

#[test]
fn ranges_win_over_a_whole_file_rule() {
    let got = entries_to_manifest(&[entry("f.txt", "A"), ranged("f.txt", "ZZ", 5, 9)]).unwrap();
    assert_eq!(got, obj(json!({"f.txt": {"5-9": "ZZ"}})));
}

#[test]
fn prefix_becomes_a_folder_rule() {
    assert_eq!(entries_to_manifest(&[prefix("/data/finance", "B")]).unwrap(), obj(json!({"/data/finance/": "B"})));
}

#[test]
fn duplicate_folder_rules_keep_the_stricter_level() {
    let got = entries_to_manifest(&[prefix("/data/finance", "B"), prefix("/data/finance/", "ZZ")]).unwrap();
    assert_eq!(got, obj(json!({"/data/finance/": "ZZ"})));
    let got = entries_to_manifest(&[prefix("/d", "B"), prefix("/d", "AZ")]).unwrap();
    assert_eq!(got, obj(json!({"/d/": "B"})), "by score: AZ is below B");
}

#[test]
fn several_whole_file_rules_keep_the_strictest() {
    let got = entries_to_manifest(&[entry("a", "C"), entry("a", "M"), entry("a", "b")]).unwrap();
    assert_eq!(got, obj(json!({"a": "M"})));
}

#[test]
fn separators_normalise_and_absolute_keys_keep_their_slash() {
    assert_eq!(entries_to_manifest(&[entry("C:\\docs\\a.txt", "B")]).unwrap(), obj(json!({"C:/docs/a.txt": "B"})));
    assert_eq!(entries_to_manifest(&[entry("/data/a.txt", "B")]).unwrap(), obj(json!({"/data/a.txt": "B"})));
}

#[test]
fn rows_are_read_as_python_reads_them() {
    // No path: skipped. No level: A. Level lower case: upper-cased. line_start null: whole file.
    let got = entries_to_manifest(&[
        json!({"level": "B"}),
        json!({"path": "a"}),
        json!({"path": "b", "level": "c", "line_start": null}),
    ])
    .unwrap();
    assert_eq!(got, obj(json!({"a": "A", "b": "C"})));
    let got = entries_to_manifest(&[json!({"path": "f", "level": "B", "line_start": "3", "line_end": 7.0})]).unwrap();
    assert_eq!(got, obj(json!({"f": {"3-7": "B"}})));
    assert!(entries_to_manifest(&[json!({"path": "f", "level": "B", "line_start": 3})]).is_err(), "line_end missing");
    assert!(entries_to_manifest(&[json!(5)]).is_err());
}

// ---------------------------------------------------------------------------------------
// Manifest parsing (what reload_from refuses)
// ---------------------------------------------------------------------------------------

#[test]
fn a_manifest_round_trips_through_its_wire_form() {
    let data = obj(json!({"/a.md": "BA", "/b.md": {"1-49": "A", "50-101": "AZ"}, "/data/finance/": "M"}));
    let m = Manifest::parse(&data).unwrap();
    assert_eq!(m.to_json(), data);
    assert_eq!(m.len(), 3);
}

#[test]
fn invalid_rule_sets_are_refused() {
    for bad in [
        json!({"a": {"5-10": "B", "8-12": "ZZ"}}),
        json!({"a": {"1-5": "B", "01-5": "C"}}),
        json!({"a": {"0-5": "B"}}),
        json!({"a": {"9-5": "B"}}),
        json!({"a": {"1-5-6": "B"}}),
        json!({"a": {"x-5": "B"}}),
        json!({"a": "b"}),
        json!({"a": "ABC"}),
        json!({"a": " B"}),
        json!({"a": "ß"}),
        json!({"a": 5}),
        json!({"d/": {"1-5": "B"}}),
        json!({"a": {"1-5": 5}}),
    ] {
        assert!(Manifest::parse(&obj(bad.clone())).is_err(), "{bad}");
    }
    // Touching ranges are fine; a folder key normalises its slashes.
    let ok = Manifest::parse(&obj(json!({"a": {"1-5": "B", "6-9": "C"}, "d\\e//": "B"}))).unwrap();
    assert!(ok.folders.contains_key("d/e/"));
}

// ---------------------------------------------------------------------------------------
// The sync, with a fake index and a fake cloud
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct FakeRules {
    rules: Mutex<Manifest>,
    applied: Mutex<Vec<(Manifest, Manifest)>>,
    queue_retag: AtomicBool,
    active: AtomicBool,
    links_refreshed: AtomicUsize,
    sources: Mutex<Option<Vec<String>>>,
    progress: Mutex<Option<RetagProgress>>,
}

impl RulesTarget for FakeRules {
    fn current(&self) -> Manifest {
        self.rules.lock().unwrap().clone()
    }
    fn refresh_links(&self) {
        self.links_refreshed.fetch_add(1, Ordering::SeqCst);
    }
    fn replace(&self, rules: &Manifest) {
        *self.rules.lock().unwrap() = rules.clone();
    }
    fn on_applied(&self, old: &Manifest, new: &Manifest) -> bool {
        self.applied.lock().unwrap().push((old.clone(), new.clone()));
        self.queue_retag.load(Ordering::SeqCst)
    }
    fn retag_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
    fn unmatched(&self) -> Option<Vec<String>> {
        let sources = self.sources.lock().unwrap().clone()?;
        let rules = self.rules.lock().unwrap();
        Some(rules.files.keys().filter(|k| !sources.contains(k)).cloned().collect())
    }
    fn retag_progress(&self) -> Option<RetagProgress> {
        self.progress.lock().unwrap().clone()
    }
}

#[derive(Default)]
struct FakeCloud {
    payload: Mutex<Option<Value>>,
    version: Mutex<Option<i64>>,
    sent: Mutex<Vec<Value>>,
    failing_reports: AtomicBool,
    pulls: AtomicUsize,
}

impl ClassificationApi for FakeCloud {
    fn fetch_version(&self) -> BoxFuture<'_, Option<i64>> {
        Box::pin(async move { *self.version.lock().unwrap() })
    }
    fn fetch(&self) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            self.pulls.fetch_add(1, Ordering::SeqCst);
            self.payload.lock().unwrap().clone().ok_or_else(|| "unreachable".to_string())
        })
    }
    fn report(&self, body: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.sent.lock().unwrap().push(body);
            if self.failing_reports.load(Ordering::SeqCst) {
                Err("503".into())
            } else {
                Ok(())
            }
        })
    }
}

fn setup(dir: &Path) -> (Arc<ClassificationSync>, Arc<FakeRules>, Arc<FakeCloud>) {
    let rules = Arc::new(FakeRules::default());
    let cloud = Arc::new(FakeCloud::default());
    let sync =
        Arc::new(ClassificationSync::new(dir.to_path_buf(), rules.clone(), cloud.clone(), SystemClock::shared()));
    (sync, rules, cloud)
}

fn level(m: &Manifest, key: &str) -> Option<String> {
    match m.files.get(key) {
        Some(FileRule::Whole(l)) => Some(l.level()),
        _ => None,
    }
}

#[test]
fn apply_persists_rules_and_version() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, _) = setup(dir.path());
    assert!(sync.apply(&[entry("finance/q3.pdf", "BA")], 3, false));
    assert_eq!(read_applied_version(dir.path()), 3);
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("security.json")).unwrap()).unwrap();
    assert_eq!(saved, json!({"finance/q3.pdf": "BA"}));
    assert_eq!(level(&rules.current(), "finance/q3.pdf").as_deref(), Some("BA"));
    assert_eq!((sync.applied_version(), sync.reported_version()), (3, 3));
    assert_eq!(rules.links_refreshed.load(Ordering::SeqCst), 1);
}

#[test]
fn an_older_or_equal_version_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, _) = setup(dir.path());
    sync.apply(&[entry("a.txt", "B")], 5, false);
    assert!(!sync.apply(&[entry("a.txt", "ZZ")], 4, false));
    assert!(!sync.apply(&[entry("a.txt", "ZZ")], 5, false));
    assert_eq!(level(&rules.current(), "a.txt").as_deref(), Some("B"));
    assert!(sync.apply(&[entry("a.txt", "ZZ")], 5, true), "unless forced");
}

#[test]
fn an_invalid_set_is_rejected_and_nothing_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, _) = setup(dir.path());
    sync.apply(&[entry("a.txt", "B")], 1, false);
    assert!(!sync.apply(&[ranged("bad.txt", "B", 5, 10), ranged("bad.txt", "ZZ", 8, 12)], 2, false));
    assert!(!sync.apply(&[entry("a.txt", "NONE")], 3, false));
    assert_eq!(level(&rules.current(), "a.txt").as_deref(), Some("B"));
    assert_eq!(sync.applied_version(), 1);
    assert_eq!(read_applied_version(dir.path()), 1);
}

#[test]
fn on_applied_receives_the_diff() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, _) = setup(dir.path());
    rules.replace(&Manifest::parse(&obj(json!({"a.txt": "B"}))).unwrap());
    sync.apply(&[entry("a.txt", "ZZ")], 1, false);
    let seen = rules.applied.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0.to_json(), obj(json!({"a.txt": "B"})));
    assert_eq!(seen[0].1.to_json(), obj(json!({"a.txt": "ZZ"})));
}

#[test]
fn the_same_rules_at_a_new_version_record_only_the_version() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, _) = setup(dir.path());
    sync.apply(&[entry("a", "B")], 1, false);
    assert!(!sync.apply(&[entry("a", "B")], 2, false));
    assert_eq!(rules.applied.lock().unwrap().len(), 1, "no retag for an unchanged set");
    assert_eq!((sync.applied_version(), read_applied_version(dir.path())), (2, 2));
}

#[test]
fn apply_notes_rules_that_match_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, _) = setup(dir.path());
    *rules.sources.lock().unwrap() = Some(vec!["/data/real.md".into()]);
    sync.apply(&[entry("/data/real.md", "B"), entry("secret.md", "ZZ")], 1, false);
    assert_eq!(sync.unmatched(), vec!["secret.md".to_string()]);
}

#[test]
fn saved_rules_load_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (first, _, _) = setup(dir.path());
    first.apply(&[entry("/data/secret.md", "ZZ")], 4, false);
    let restored = load_persisted(dir.path()).unwrap();
    let (again, rules, _) = setup(dir.path());
    rules.replace(&restored);
    assert!(!again.apply(&[entry("/data/secret.md", "ZZ")], 4, false));
    assert_eq!(level(&rules.current(), "/data/secret.md").as_deref(), Some("ZZ"));
}

#[test]
fn nothing_saved_reads_as_version_zero_and_no_rules() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(read_applied_version(dir.path()), 0);
    assert!(load_persisted(dir.path()).is_none());
    std::fs::write(dir.path().join(".security_version"), " 7\n").unwrap();
    assert_eq!(read_applied_version(dir.path()), 7);
    std::fs::write(dir.path().join(".security_version"), "x").unwrap();
    assert_eq!(read_applied_version(dir.path()), 0);
}

#[test]
fn never_synced_fails_closed_and_the_first_sync_opens_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, _, _) = setup(dir.path());
    assert!(!sync.is_synced());
    assert_eq!(sync.default_level(), Clearance::MAX);
    assert!(sync.apply(&[entry("a", "B")], 1, false));
    assert!(sync.is_synced());
    assert_eq!(sync.default_level(), Clearance::MIN);
}

#[tokio::test]
async fn a_failed_pull_does_not_count_as_synced_but_an_empty_answer_does() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, _, cloud) = setup(dir.path());
    assert!(!sync.pull(false).await);
    assert!(!sync.is_synced());
    *cloud.payload.lock().unwrap() = Some(json!({"entries": 5, "version": 1}));
    assert!(!sync.pull(false).await);
    assert!(!sync.is_synced(), "a malformed answer is not a sync");
    *cloud.payload.lock().unwrap() = Some(json!({"entries": [], "version": 0}));
    sync.pull(false).await;
    assert!(sync.is_synced());
    assert_eq!(sync.default_level(), Clearance::MIN);
}

#[test]
fn rules_saved_by_a_previous_run_count_as_synced() {
    let dir = tempfile::tempdir().unwrap();
    let (first, _, _) = setup(dir.path());
    first.apply(&[entry("/data/secret.md", "ZZ")], 4, false);
    let (again, _, _) = setup(dir.path());
    assert!(again.is_synced());
    assert_eq!(again.default_level(), Clearance::MIN);
}

#[tokio::test]
async fn the_last_synced_rules_stay_when_the_cloud_later_fails() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, _, cloud) = setup(dir.path());
    *cloud.payload.lock().unwrap() = Some(json!({"entries": [entry("a", "M")], "version": 2}));
    assert!(sync.pull(false).await);
    *cloud.payload.lock().unwrap() = None;
    assert!(!sync.pull(false).await);
    assert!(sync.is_synced());
    assert_eq!(sync.default_level(), Clearance::MIN);
}

#[tokio::test]
async fn a_pull_applies_what_the_cloud_holds_and_a_failure_keeps_the_rules() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, cloud) = setup(dir.path());
    *cloud.payload.lock().unwrap() = Some(json!({"entries": [entry("a", "M")], "version": 2}));
    assert!(sync.pull(false).await);
    assert_eq!(level(&rules.current(), "a").as_deref(), Some("M"));
    *cloud.payload.lock().unwrap() = None;
    assert!(!sync.pull(false).await, "unreachable");
    *cloud.payload.lock().unwrap() = Some(json!([1, 2]));
    assert!(!sync.pull(false).await, "not an object");
    *cloud.payload.lock().unwrap() = Some(json!({"entries": 5, "version": 9}));
    assert!(!sync.pull(false).await, "entries not a list");
    assert_eq!(level(&rules.current(), "a").as_deref(), Some("M"));
    assert_eq!(sync.applied_version(), 2);
}

#[tokio::test]
async fn an_announced_version_is_pulled_only_when_newer() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, _, cloud) = setup(dir.path());
    *cloud.payload.lock().unwrap() = Some(json!({"entries": [entry("a", "M")], "version": 3}));
    sync.announced(3).await;
    assert_eq!(cloud.pulls.load(Ordering::SeqCst), 1);
    sync.announced(2).await;
    sync.announced(3).await;
    assert_eq!(cloud.pulls.load(Ordering::SeqCst), 1);
    sync.announced(4).await;
    assert_eq!(cloud.pulls.load(Ordering::SeqCst), 2);
}

// ---------------------------------------------------------------------------------------
// Status reports (TestReportUnmatched, TestReportRetag)
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn reports_once_per_change() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, cloud) = setup(dir.path());
    *rules.sources.lock().unwrap() = Some(vec!["/data/real.md".into()]);
    sync.apply(&[entry("/data/real.md", "B"), entry("secret.md", "ZZ")], 3, false);
    assert!(sync.report_unmatched(true).await);
    assert_eq!(*cloud.sent.lock().unwrap(), vec![json!({"version": 3, "unmatched": ["secret.md"]})]);
    assert!(!sync.report_unmatched(true).await, "nothing changed");
    rules.sources.lock().unwrap().as_mut().unwrap().push("secret.md".into());
    assert!(sync.report_unmatched(true).await);
    assert_eq!(cloud.sent.lock().unwrap().last().unwrap(), &json!({"version": 3, "unmatched": []}));
}

#[tokio::test]
async fn a_failed_report_is_retried() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, _, cloud) = setup(dir.path());
    cloud.failing_reports.store(true, Ordering::SeqCst);
    assert!(!sync.report_unmatched(true).await);
    assert!(!sync.report_unmatched(true).await);
    assert_eq!(cloud.sent.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn no_retag_key_before_any_retag_and_its_shape_after() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, cloud) = setup(dir.path());
    assert!(sync.report_unmatched(true).await);
    assert_eq!(cloud.sent.lock().unwrap()[0], json!({"version": 0, "unmatched": []}));
    *rules.progress.lock().unwrap() = Some(RetagProgress { in_progress: true, done: 0, total: 0, failed: false });
    sync.report_unmatched(false).await;
    assert_eq!(
        cloud.sent.lock().unwrap().last().unwrap()["retag"],
        json!({"in_progress": true, "done": 0, "total": 0, "target_version": 0, "last_error": null})
    );
    assert!(!sync.report_unmatched(false).await, "unchanged: deduped");
    *rules.progress.lock().unwrap() = Some(RetagProgress { in_progress: false, done: 100, total: 100, failed: true });
    sync.report_unmatched(false).await;
    assert_eq!(cloud.sent.lock().unwrap().last().unwrap()["retag"]["last_error"], json!(RETAG_FAILED_MESSAGE));
}

#[tokio::test]
async fn the_version_stays_old_until_the_retag_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, cloud) = setup(dir.path());
    rules.queue_retag.store(true, Ordering::SeqCst);
    rules.active.store(true, Ordering::SeqCst);
    sync.apply(&[entry("/d/a.md", "B")], 5, false);
    assert_eq!(sync.applied_version(), 5, "taken in");
    assert_eq!(read_applied_version(dir.path()), 0, "not saved: its retag has not finished");
    sync.report_unmatched(true).await;
    assert_eq!(cloud.sent.lock().unwrap().last().unwrap()["version"], 0, "nor reported");

    sync.retag_drained();
    assert_eq!(sync.reported_version(), 0, "a drain does not settle while another retag is queued");

    rules.active.store(false, Ordering::SeqCst);
    sync.retag_drained();
    assert_eq!(read_applied_version(dir.path()), 5);
    assert!(load_persisted(dir.path()).is_some());
    sync.report_unmatched(true).await;
    assert_eq!(cloud.sent.lock().unwrap().last().unwrap()["version"], 5);
}

#[test]
fn a_restart_during_the_retag_starts_from_the_old_version() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, _) = setup(dir.path());
    rules.queue_retag.store(true, Ordering::SeqCst);
    rules.active.store(true, Ordering::SeqCst);
    sync.apply(&[entry("/d/a.md", "B")], 5, false);
    let (again, _, _) = setup(dir.path());
    assert_eq!((again.applied_version(), again.reported_version()), (0, 0));
    assert!(again.apply(&[entry("/d/a.md", "B")], 5, false), "it pulls and retags again");
}

#[tokio::test]
async fn progress_reports_are_throttled_but_start_and_end_are_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let (sync, rules, cloud) = setup(dir.path());
    let tasks = sync.spawn_background(Arc::new(|| true));
    let sent = || cloud.sent.lock().unwrap().clone();

    *rules.progress.lock().unwrap() = Some(RetagProgress { in_progress: true, done: 0, total: 100, failed: false });
    sync.retag_changed();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(sent().len(), 1, "start: prompt");

    for i in 1..30 {
        *rules.progress.lock().unwrap() = Some(RetagProgress { in_progress: true, done: i, total: 100, failed: false });
        sync.retag_changed();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(sent().len(), 1, "throttled");
    tokio::time::sleep(Duration::from_secs_f64(RETAG_REPORT_SECONDS)).await;
    assert_eq!(sent().len(), 2, "one coalesced report");
    assert_eq!(sent()[1]["retag"]["done"], 29);

    *rules.progress.lock().unwrap() = Some(RetagProgress { in_progress: false, done: 100, total: 100, failed: false });
    sync.retag_changed();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(sent().len(), 3, "end: prompt");
    assert_eq!(sent()[2]["retag"]["in_progress"], false);
    for t in tasks {
        t.abort();
    }
}
