//! File → folder links (`POST /sources/link`): a file source takes a folder source's level
//! without being moved (`sources/link_registry.py`). Kept in `links.json` as
//! `{"links": {"<file>": "<folder>"}}`.

use std::collections::BTreeMap;
use std::path::Path;

/// The links on disk (empty when the file is missing or unreadable).
pub fn load(file: &Path) -> BTreeMap<String, String> {
    let Ok(text) = std::fs::read_to_string(file) else { return BTreeMap::new() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return BTreeMap::new() };
    v.get("links")
        .and_then(|l| l.as_object())
        .map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
        .unwrap_or_default()
}

/// Writes the links.
pub fn save(file: &Path, links: &BTreeMap<String, String>) -> std::io::Result<()> {
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&serde_json::json!({ "links": links }))?)?;
    std::fs::rename(tmp, file)
}
