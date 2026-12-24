//! File-name mentions (`RetrieveRequest.source_mentions`), resolved without an existence
//! oracle (RFC 0002 §10).
//!
//! The cloud finds file names in the person's question and sends them as mentions, expecting
//! the search to be pinned to those documents. A mention is matched, case-insensitively and
//! exactly, against the file's name, its path under its source root, that path in the form
//! results carry ([`crate::paths::wire_source`]) and its absolute path, **among files whose
//! lowest chunk level is at or below the grant's level only**. A file above the level is never
//! looked at: it is not listed, not compared, and nothing about it reaches a result, a count
//! or a log line. A mention that matches no such file is the same as no mention at all: the
//! same search, the same answer, whether the name exists above the level or nowhere. So the
//! answer cannot tell a caller which names exist at levels it may not read.
//!
//! When one or more files resolve the search is pinned: it runs with the widest `k` and only
//! hits from those files are kept, cut to the request's `k` ([`restrict`]). The retriever's
//! own per-file cap still applies inside the wide search.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use crate::node::Node;
use crate::paths::{key_of, wire_source};

/// The files a request is pinned to: (index source id, path under the root).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    files: HashSet<(i64, String)>,
}

impl Pin {
    /// How many files the mentions resolved to (for tests).
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether no file is pinned.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// A name as it is compared: `/`-separated, trimmed, lower-cased.
fn norm(s: &str) -> String {
    s.trim().replace('\\', "/").to_lowercase()
}

/// The spellings of one file a mention may use, normalised.
fn spellings(root: &str, rel_path: &str, home: Option<&Path>) -> [String; 4] {
    let rel = rel_path.replace('\\', "/");
    let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
    let root_path = Path::new(root);
    [norm(&name), norm(&rel), norm(&wire_source(root_path, &rel, home)), norm(&key_of(&root_path.join(&rel)))]
}

/// The files `mentions` resolve to among those at or below `max_level`; `None` when none do
/// (and when there are no mentions): then nothing about the request changes.
pub fn resolve(node: &Node, mentions: &[String], max_level: i64) -> Option<Pin> {
    let wanted: HashSet<String> = mentions.iter().map(|m| norm(m)).filter(|m| !m.is_empty()).collect();
    if wanted.is_empty() {
        return None;
    }
    let home = crate::nodelog::home_dir();
    let reader = node.index.reader().ok()?;
    let mut roots: BTreeMap<i64, String> = BTreeMap::new();
    let mut files = HashSet::new();
    let mut after = 0;
    loop {
        let page = reader.ledger_page(Some(index::Status::Indexed), after, 1000).ok()?;
        let Some(last) = page.last().map(|f| f.file_id) else { break };
        for f in &page {
            // The level test comes first: a file above the grant is not examined at all.
            if f.level > max_level {
                continue;
            }
            let root = roots
                .entry(f.source_id)
                .or_insert_with(|| reader.source_root(f.source_id).ok().flatten().unwrap_or_default());
            if spellings(root, &f.rel_path, home.as_deref()).iter().any(|s| wanted.contains(s)) {
                files.insert((f.source_id, f.rel_path.clone()));
            }
        }
        if page.len() < 1000 {
            break;
        }
        after = last;
    }
    // Tabular files the same way (a Parquet file has no text rows in the index).
    if let Some(store) = &node.tabular {
        for rec in store.files().unwrap_or_default() {
            if rec.level > max_level {
                continue;
            }
            let root = roots
                .entry(rec.source_id)
                .or_insert_with(|| reader.source_root(rec.source_id).ok().flatten().unwrap_or_default());
            if spellings(root, &rec.rel_path, home.as_deref()).iter().any(|s| wanted.contains(s)) {
                files.insert((rec.source_id, rec.rel_path.clone()));
            }
        }
    }
    if files.is_empty() {
        None
    } else {
        Some(Pin { files })
    }
}

/// The `k` to search with: the widest, when pinned.
pub fn search_k(pin: &Option<Pin>, k: usize) -> usize {
    if pin.is_some() {
        retrieve::MAX_K
    } else {
        k
    }
}

/// Keeps only the hits of pinned files, each list cut to `k`. No pin: nothing changes.
pub fn restrict(pin: &Option<Pin>, resp: &mut retrieve::Response, node: &Node, max_level: i64, k: usize) {
    let Some(pin) = pin else { return };
    let Ok(reader) = node.index.reader() else {
        for list in &mut resp.lists {
            list.results.clear();
        }
        return;
    };
    let k = k.clamp(1, retrieve::MAX_K);
    for list in &mut resp.lists {
        list.results.retain(|h| matches!(reader.chunk_location(h.chunk_id, max_level), Ok(Some(loc)) if pin.files.contains(&(loc.source_id, loc.rel_path.clone()))));
        list.results.truncate(k);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_known_by_its_name_its_paths_and_the_wire_form() {
        let s = spellings("/data/Projects/Alpha", "Notes/Q3 Budget.xlsx", Some(Path::new("/home/u")));
        assert_eq!(s[0], "q3 budget.xlsx");
        assert_eq!(s[1], "notes/q3 budget.xlsx");
        assert_eq!(s[2], "alpha/notes/q3 budget.xlsx");
        assert_eq!(s[3], "/data/projects/alpha/notes/q3 budget.xlsx");
        // A root that is the home directory goes by `~`.
        let s = spellings("/home/u", "a.md", Some(Path::new("/home/u")));
        assert_eq!(s[2], "~/a.md");
        assert_eq!(norm("  Notes\\A.MD "), "notes/a.md");
    }
}
