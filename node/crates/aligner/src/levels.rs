//! Clearance levels for files and chunks, from the classification rules the relay crate syncs
//! (`relay::classifications`). The resolution is `SecurityManifest`'s (Python), with one
//! difference the relay crate made: a file no rule covers takes
//! `ClassificationSync::default_level()` (`ZZ` until the node has synced once, then `A`), not
//! always `A`.
//!
//! Google Drive files are stricter still: one no rule covers takes [`DRIVE_UNCLASSIFIED_LEVEL`]
//! (the top of the ladder) whether or not the node has synced, and only rules at or below the
//! Drive cache folder (or a file rule, or a link) cover them; a folder rule above the cache (the
//! home directory, say) does not reach into it.
//!
//! [`Rules`] is the live rule set ([`relay::classifications::RulesTarget`]); a change calls the
//! retag hook the node installs, which re-examines every file whose level may have moved.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use relay::classifications::{
    folder_key, load_persisted, normalise_key, read_applied_version, ClassificationSync, FileRule, Manifest,
    RetagProgress, RulesTarget, SYNCED_DEFAULT_LEVEL, UNSYNCED_LEVEL,
};
use relay::clearance::Clearance;

/// The index's integer level for a clearance: its score (`A` = 0 … `ZZ` = 701).
pub fn to_index(c: Clearance) -> i64 {
    i64::from(c.score())
}

/// The clearance for an index level (scores out of range clamp to the ladder).
pub fn from_index(level: i64) -> Clearance {
    let s = level.clamp(0, i64::from(Clearance::MAX.score()));
    let tier = (s / 27) as u8;
    let sub = (s % 27) as u8;
    let mut text = String::new();
    text.push((b'A' + tier) as char);
    if sub > 0 {
        text.push((b'A' + sub - 1) as char);
    }
    Clearance::parse(&text).unwrap_or(Clearance::MAX)
}

/// What the node does when the rules change: re-examine files. Returns whether anything was
/// queued (then [`ClassificationSync::retag_drained`] must be called when it finishes).
pub type RetagHook = Arc<dyn Fn() -> bool + Send + Sync>;

/// Progress counters of a retag, kept by the node.
#[derive(Debug, Default)]
pub struct RetagCounters {
    /// Files queued for re-examination by the current retag.
    pub total: std::sync::atomic::AtomicU64,
    /// Of those, finished.
    pub done: std::sync::atomic::AtomicU64,
}

/// The level of a Google Drive file no classification rule covers: the most restrictive level,
/// always (not [`SYNCED_DEFAULT_LEVEL`]). A Drive file is the owner's only by registration, never
/// by having been put in a folder they classified, so it fails closed until a rule names it.
pub const DRIVE_UNCLASSIFIED_LEVEL: Clearance = Clearance::MAX;

/// The live rules and links, and how levels resolve against them.
pub struct Rules {
    base_dir: PathBuf,
    /// The Drive cache folder's rule key (`folder_key`), under which [`DRIVE_UNCLASSIFIED_LEVEL`]
    /// is the default.
    drive_root: Option<String>,
    manifest: RwLock<Manifest>,
    links: RwLock<BTreeMap<String, String>>,
    sync: OnceLock<Arc<ClassificationSync>>,
    hook: OnceLock<RetagHook>,
    /// The current retag's progress.
    pub retag: RetagCounters,
}

impl std::fmt::Debug for Rules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rules").field("base_dir", &self.base_dir).finish()
    }
}

impl Rules {
    /// The rules saved under `base_dir` by an earlier sync, if any.
    pub fn load(base_dir: &Path) -> Rules {
        Rules {
            base_dir: base_dir.to_path_buf(),
            drive_root: Some(folder_key(&crate::paths::key_of(&base_dir.join(gdrive::CACHE_DIR)))),
            manifest: RwLock::new(load_persisted(base_dir).unwrap_or_default()),
            links: RwLock::new(BTreeMap::new()),
            sync: OnceLock::new(),
            hook: OnceLock::new(),
            retag: RetagCounters::default(),
        }
    }

    /// Rules from a manifest (tests).
    pub fn from_manifest(manifest: Manifest) -> Rules {
        Rules {
            base_dir: PathBuf::new(),
            drive_root: None,
            manifest: RwLock::new(manifest),
            links: RwLock::new(BTreeMap::new()),
            sync: OnceLock::new(),
            hook: OnceLock::new(),
            retag: RetagCounters::default(),
        }
    }

    /// Connects the sync, whose `default_level()` decides uncovered files from now on.
    pub fn attach_sync(&self, sync: Arc<ClassificationSync>) {
        let _ = self.sync.set(sync);
    }

    /// The same rules with the Drive cache folder at `root` (tests; [`Rules::load`] sets it to
    /// the home's).
    pub fn with_drive_root(mut self, root: &Path) -> Rules {
        self.drive_root = Some(folder_key(&crate::paths::key_of(root)));
        self
    }

    /// Whether `abs_key` names something in the Drive cache folder.
    pub fn is_drive(&self, abs_key: &str) -> bool {
        self.drive_key_floor(&normalise_key(abs_key)) > 0
    }

    /// The length of the Drive cache folder's key when `key` is inside it, else 0: folder rules
    /// shorter than this (above the cache) do not cover the key.
    fn drive_key_floor(&self, key: &str) -> usize {
        self.drive_root.as_deref().filter(|r| key.starts_with(r)).map_or(0, str::len)
    }

    /// The sync, once attached.
    pub fn sync(&self) -> Option<&Arc<ClassificationSync>> {
        self.sync.get()
    }

    /// Installs the retag hook.
    pub fn set_retag_hook(&self, hook: RetagHook) {
        let _ = self.hook.set(hook);
    }

    /// Replaces the file → folder links (`/sources/link`).
    pub fn set_links(&self, links: BTreeMap<String, String>) {
        let normalised = links.into_iter().map(|(f, d)| (normalise_key(&f), folder_key(&d))).collect();
        *self.links.write().unwrap_or_else(|e| e.into_inner()) = normalised;
    }

    /// Whether rules have been synced once (here or in an earlier run).
    pub fn is_synced(&self) -> bool {
        match self.sync.get() {
            Some(s) => s.is_synced(),
            None => read_applied_version(&self.base_dir) > 0 || load_persisted(&self.base_dir).is_some(),
        }
    }

    /// The level of anything no rule covers.
    pub fn default_level(&self) -> Clearance {
        match self.sync.get() {
            Some(s) => s.default_level(),
            None if self.is_synced() => SYNCED_DEFAULT_LEVEL,
            None => UNSYNCED_LEVEL,
        }
    }

    /// A snapshot of the rules in force.
    pub fn manifest(&self) -> Manifest {
        self.manifest.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The resolver for one file, under the rules in force now.
    pub fn for_file(&self, abs_key: &str) -> FileLevels {
        let m = self.manifest.read().unwrap_or_else(|e| e.into_inner());
        let links = self.links.read().unwrap_or_else(|e| e.into_inner());
        let key = normalise_key(abs_key);
        let default = if self.drive_key_floor(&key) > 0 { DRIVE_UNCLASSIFIED_LEVEL } else { self.default_level() };
        let longest = |k: &str| -> Option<Clearance> {
            let floor = self.drive_key_floor(k);
            m.folders
                .iter()
                .filter(|(f, _)| k.starts_with(f.as_str()) && f.len() >= floor)
                .max_by_key(|(f, _)| f.len())
                .map(|(_, l)| *l)
        };
        let inherited = longest(&key).or_else(|| links.get(&key).and_then(|linked| longest(linked))).unwrap_or(default);
        match m.files.get(&key) {
            Some(FileRule::Whole(l)) => FileLevels { inherited, whole: Some(*l), ranges: Vec::new() },
            Some(FileRule::Ranges(r)) => {
                FileLevels { inherited, whole: None, ranges: r.iter().map(|(&(s, e), &l)| (s, e, l)).collect() }
            }
            None => FileLevels { inherited, whole: None, ranges: Vec::new() },
        }
    }
}

/// How levels resolve inside one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileLevels {
    /// The level from the nearest folder rule (or a link's folder, or the default).
    pub inherited: Clearance,
    /// A whole-file rule.
    pub whole: Option<Clearance>,
    /// Line ranges `(start, end, level)`, 1-based inclusive, sorted.
    pub ranges: Vec<(u64, u64, Clearance)>,
}

impl FileLevels {
    /// The level of lines `start..=end` (1-based). When a chunk spans a boundary the
    /// strictest level wins; lines no range covers take the inherited level
    /// (`resolve_for_chunk`).
    pub fn for_lines(&self, start: u64, end: u64) -> Clearance {
        if self.ranges.is_empty() {
            return self.whole.unwrap_or(self.inherited);
        }
        let overlapping: Vec<_> = self.ranges.iter().filter(|(s, e, _)| *s <= end && *e >= start).collect();
        let mut level = overlapping.iter().map(|(_, _, l)| *l).max().unwrap_or(Clearance::MIN);
        let mut covered_to = start.saturating_sub(1);
        for (s, e, _) in &overlapping {
            if *s > covered_to + 1 {
                break;
            }
            covered_to = covered_to.max(*e);
        }
        if covered_to < end {
            level = level.max(self.inherited);
        }
        level
    }

    /// The level of a chunk whose line numbers do not map to the file (converted documents):
    /// the strictest level any part of the file has.
    pub fn strictest(&self) -> Clearance {
        if self.ranges.is_empty() {
            return self.whole.unwrap_or(self.inherited);
        }
        self.ranges.iter().map(|(_, _, l)| *l).max().unwrap_or(self.inherited).max(self.inherited)
    }

    /// The lowest level any part of the file has (`lowest_level`): who can see some of it.
    pub fn lowest(&self) -> Clearance {
        if self.ranges.is_empty() {
            return self.whole.unwrap_or(self.inherited);
        }
        self.ranges.iter().map(|(_, _, l)| *l).min().unwrap_or(self.inherited).min(self.inherited)
    }
}

impl RulesTarget for Rules {
    fn current(&self) -> Manifest {
        self.manifest()
    }

    fn replace(&self, rules: &Manifest) {
        *self.manifest.write().unwrap_or_else(|e| e.into_inner()) = rules.clone();
    }

    fn on_applied(&self, _old: &Manifest, _new: &Manifest) -> bool {
        // Every file whose stored level differs from what the rules give now is re-examined;
        // comparing against the stored levels (not old against new) also catches the default
        // moving from ZZ to A at the first sync.
        match self.hook.get() {
            Some(h) => h(),
            None => false,
        }
    }

    fn retag_active(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        self.retag.done.load(SeqCst) < self.retag.total.load(SeqCst)
    }

    fn retag_progress(&self) -> Option<RetagProgress> {
        use std::sync::atomic::Ordering::SeqCst;
        let total = self.retag.total.load(SeqCst);
        if total == 0 {
            return None;
        }
        let done = self.retag.done.load(SeqCst).min(total);
        Some(RetagProgress { in_progress: done < total, done, total, failed: false })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn c(s: &str) -> Clearance {
        Clearance::parse(s).unwrap()
    }

    #[test]
    fn index_levels_round_trip() {
        for s in ["A", "AC", "B", "C", "Z", "ZZ"] {
            assert_eq!(from_index(to_index(c(s))), c(s));
        }
    }

    #[test]
    fn resolution_follows_the_python_rules() {
        let mut data = serde_json::Map::new();
        data.insert("/d/secret/".into(), "C".into());
        data.insert("/d/secret/open.txt".into(), "A".into());
        data.insert("/d/r.txt".into(), serde_json::json!({"3-5": "D"}));
        let rules = Rules::from_manifest(Manifest::parse(&data).unwrap());
        // No sync attached and no saved rules: fail closed.
        assert_eq!(rules.for_file("/elsewhere/x.txt").inherited, UNSYNCED_LEVEL);
        assert_eq!(rules.for_file("/d/secret/a/b.txt").for_lines(1, 1), c("C"));
        assert_eq!(rules.for_file("/d/secret/open.txt").for_lines(1, 9), c("A"));
        let r = rules.for_file("/d/r.txt");
        assert_eq!(r.for_lines(3, 4), c("D"));
        assert_eq!(r.for_lines(1, 2), UNSYNCED_LEVEL);
        assert_eq!(r.lowest(), c("D"));
        assert_eq!(r.strictest(), UNSYNCED_LEVEL);
    }

    #[test]
    fn an_unclassified_drive_file_takes_the_most_restrictive_level_even_after_a_sync() {
        assert_eq!(DRIVE_UNCLASSIFIED_LEVEL, Clearance::MAX);
        let home = tempfile::tempdir().unwrap();
        let base = home.path();
        let drive = base.join(gdrive::CACHE_DIR);
        let key = |p: &Path| crate::paths::key_of(p);
        let mut data = serde_json::Map::new();
        // An open folder above the cache does not reach into it; one inside it does.
        data.insert(format!("{}/", key(base)), "A".into());
        data.insert(format!("{}/open/", key(&drive)), "B".into());
        data.insert(format!("{}/f2/doc.txt", key(&drive)), "C".into());
        // Saved rules: the node has synced, so local files no rule covers default open.
        std::fs::write(base.join("security.json"), serde_json::Value::Object(data).to_string()).unwrap();
        let rules = Rules::load(base);
        assert!(rules.is_synced());
        assert_eq!(rules.default_level(), SYNCED_DEFAULT_LEVEL);

        let doc = key(&drive.join("f1/doc.txt"));
        assert!(rules.is_drive(&doc));
        assert_eq!(rules.for_file(&doc).inherited, DRIVE_UNCLASSIFIED_LEVEL);
        assert_eq!(rules.for_file(&doc).lowest(), Clearance::MAX);
        assert_eq!(rules.for_file(&key(&drive.join("open/x/doc.txt"))).lowest(), c("B"));
        assert_eq!(rules.for_file(&key(&drive.join("f2/doc.txt"))).lowest(), c("C"));
        // Local files: the open folder applies, and an uncovered one takes the synced default.
        assert_eq!(rules.for_file(&key(&base.join("notes.txt"))).lowest(), c("A"));
        assert!(!rules.is_drive(&key(&base.join("notes.txt"))));
        assert_eq!(rules.for_file("/elsewhere/x.txt").lowest(), SYNCED_DEFAULT_LEVEL);
        // A folder that merely starts with the cache's name is not the cache.
        let sibling = format!("{}-other/x.txt", key(&drive));
        assert!(!rules.is_drive(&sibling));
        assert_eq!(rules.for_file(&sibling).lowest(), c("A"));
        // Without the Drive root (rules from a manifest), nothing is treated as Drive.
        assert!(!Rules::from_manifest(Manifest::default()).is_drive(&doc));
        assert!(Rules::from_manifest(Manifest::default()).with_drive_root(&drive).is_drive(&doc));
    }
}
