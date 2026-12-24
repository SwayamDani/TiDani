// What this computer shares: the paths in app-config.json, written out for the aligner as
// sources.json. A path may not overlap one already shared, either way round.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::config::AppConfig;

#[derive(Debug, Serialize, Deserialize, Clone)]
struct SourceEntry {
    id: String,
    path: String,
    kind: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct SourcesFile {
    sources: Vec<SourceEntry>,
}

fn canonical(path: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(path);
    if !p.exists() {
        return Err(format!("Path does not exist: {path}"));
    }
    p.canonicalize().map_err(|e| e.to_string())
}

/// A path as the aligner and the config spell it: forward slashes. On Windows, without the
/// `\\?\` that canonicalize adds.
pub fn key(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/")
}

fn is_within(child: &Path, parent: &Path) -> bool {
    match (child.canonicalize(), parent.canonicalize()) {
        (Ok(c), Ok(p)) => c == p || c.starts_with(&p),
        _ => false,
    }
}

/// Why `new` can't be shared beside `existing`, if it can't.
fn overlap(new: &Path, existing: &[String]) -> Option<String> {
    let new_key = key(new);
    for ex in existing {
        let Ok(ex_path) = canonical(ex) else { continue };
        let ex_key = key(&ex_path);
        if new_key == ex_key {
            return Some(format!("Already shared: {ex_key}"));
        }
        if ex_path.is_dir() && is_within(new, &ex_path) {
            return Some(format!("Already shared as part of {ex_key}"));
        }
        if new.is_dir() && is_within(&ex_path, new) {
            return Some(format!("{ex_key} is already shared, and is inside this folder"));
        }
    }
    None
}

/// sources.json for these paths, keeping the id of each one it already listed.
pub fn write_file(paths: &[String]) -> Result<(), String> {
    let file = AppConfig::sources_json_path();
    std::fs::create_dir_all(file.parent().ok_or("Invalid sources.json path")?).map_err(|e| e.to_string())?;
    let mut by_path: HashMap<String, SourceEntry> = std::fs::read_to_string(&file)
        .ok()
        .and_then(|c| serde_json::from_str::<SourcesFile>(&c).ok())
        .map(|f| f.sources.into_iter().map(|e| (e.path.replace('\\', "/"), e)).collect())
        .unwrap_or_default();
    let mut sources = Vec::new();
    for raw in paths {
        // A shared folder that was since deleted or unplugged stays listed: the aligner skips it.
        let (path_key, kind) = match canonical(raw) {
            Ok(p) => (key(&p), if p.is_file() { "file" } else { "directory" }),
            Err(_) => (raw.replace('\\', "/"), "directory"),
        };
        let id = by_path.remove(&path_key).map(|e| e.id).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        sources.push(SourceEntry { id, path: path_key, kind: kind.to_string() });
    }
    let content = serde_json::to_string_pretty(&SourcesFile { sources }).map_err(|e| e.to_string())?;
    std::fs::write(&file, content).map_err(|e| e.to_string())
}

/// Add `path` to what this computer shares. Returns its key.
pub fn add(path: &str) -> Result<String, String> {
    let new = canonical(path)?;
    let path_key = key(&new);
    AppConfig::update(|config| {
        if let Some(why) = overlap(&new, &config.aligner_sources) {
            return Err(why);
        }
        config.aligner_sources.push(path_key.clone());
        Ok(config.aligner_sources.clone())
    })
    .and_then(|r| r)
    .and_then(|all| write_file(&all))?;
    Ok(path_key)
}

/// Stop sharing `path`. Returns its key.
pub fn remove(path: &str) -> Result<String, String> {
    let path_key = canonical(path).map(|p| key(&p)).unwrap_or_else(|_| path.replace('\\', "/"));
    AppConfig::update(|config| {
        let before = config.aligner_sources.len();
        config.aligner_sources.retain(|p| p.replace('\\', "/") != path_key);
        if config.aligner_sources.len() == before {
            return Err(format!("Not shared: {path_key}"));
        }
        Ok(config.aligner_sources.clone())
    })
    .and_then(|r| r)
    .and_then(|all| write_file(&all))?;
    Ok(path_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlaps_either_way_round_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().join("reports");
        let inner = outer.join("2026");
        std::fs::create_dir_all(&inner).unwrap();
        let other = dir.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let shared = vec![key(&outer.canonicalize().unwrap())];

        assert!(overlap(&outer.canonicalize().unwrap(), &shared).unwrap().starts_with("Already shared:"));
        assert!(overlap(&inner.canonicalize().unwrap(), &shared).unwrap().starts_with("Already shared as part of"));
        assert!(overlap(&dir.path().canonicalize().unwrap(), &shared).unwrap().ends_with("is inside this folder"));
        assert_eq!(overlap(&other.canonicalize().unwrap(), &shared), None);
    }

    #[test]
    fn a_path_is_keyed_with_forward_slashes() {
        assert_eq!(key(Path::new(r"\\?\C:\Users\a\Reports")), "C:/Users/a/Reports");
        assert_eq!(key(Path::new("/home/a/Reports")), "/home/a/Reports");
    }
}
