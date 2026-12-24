//! Where the node keeps things: `~/.swarm/aligner` (the same directory the Python aligner and
//! the agent use), and where the embedding model is found.

use std::path::{Path, PathBuf};

/// The node's home directory and the files in it.
#[derive(Debug, Clone)]
pub struct Home {
    /// `~/.swarm/aligner`, or wherever `--home` / `SWARM_ALIGNER_HOME` put it.
    pub base: PathBuf,
}

impl Home {
    /// `--home`, else `SWARM_ALIGNER_HOME`, else `$HOME/.swarm/aligner`.
    pub fn locate(flag: Option<&Path>) -> Home {
        if let Some(p) = flag {
            return Home { base: p.to_path_buf() };
        }
        if let Some(p) = std::env::var_os("SWARM_ALIGNER_HOME").filter(|v| !v.is_empty()) {
            return Home { base: PathBuf::from(p) };
        }
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Home { base: home.join(".swarm").join("aligner") }
    }

    /// A home at `base` (tests).
    pub fn at(base: impl Into<PathBuf>) -> Home {
        Home { base: base.into() }
    }

    /// Creates the home and its index directory, owner-only (0700 on Unix, a protected DACL on
    /// Windows), and tightens the files already in them that the node writes. Failing to
    /// restrict them is an error: the node does not run in a directory others can read.
    ///
    /// Also sets the process umask to 077 (Unix), so the files the stores' libraries create
    /// later (SQLite and DuckDB files, WALs, `-shm`) are owner-only from the moment they exist.
    pub fn create(&self) -> std::io::Result<()> {
        secrets::perms::private_umask();
        secrets::perms::create_private_dir(&self.base)?;
        secrets::perms::create_private_dir(&self.index_dir())?;
        for dir in [self.base.clone(), self.index_dir()] {
            for e in std::fs::read_dir(&dir)?.flatten() {
                if e.file_type().is_ok_and(|t| t.is_file()) {
                    secrets::perms::private_file(&e.path())?;
                }
            }
        }
        Ok(())
    }

    /// `sources.json`, the watch sources (same format as the Python aligner and the agent).
    pub fn sources_file(&self) -> PathBuf {
        self.base.join("sources.json")
    }
    /// The local admin token the agent reads.
    pub fn admin_token(&self) -> PathBuf {
        self.base.join(".admin_token")
    }
    /// `.swarmignore`.
    pub fn swarmignore(&self) -> PathBuf {
        self.base.join(".swarmignore")
    }
    /// Directory of the index store (`index.db` and its vector files).
    pub fn index_dir(&self) -> PathBuf {
        self.base.join("index")
    }
    /// The index database.
    pub fn index_db(&self) -> PathBuf {
        self.index_dir().join("index.db")
    }
    /// The tabular DuckDB store.
    pub fn tabular_db(&self) -> PathBuf {
        self.index_dir().join("tabular.duckdb")
    }
    /// The append-only access log (RFC 0002 §10).
    pub fn access_log(&self) -> PathBuf {
        self.base.join("access.log")
    }
    /// File → folder links (`/sources/link`).
    pub fn links_file(&self) -> PathBuf {
        self.base.join("links.json")
    }
    /// The Google Drive root: staged files live here while their job runs.
    pub fn gdrive_root(&self) -> PathBuf {
        self.base.join(gdrive::CACHE_DIR)
    }
    /// The Google Drive sync state file.
    pub fn gdrive_state(&self) -> PathBuf {
        self.base.join("gdrive.state")
    }
    /// The model directory installed beside the node, if none is given.
    pub fn installed_model(&self) -> PathBuf {
        self.base.join("models").join("embed")
    }
}

/// Where the model directory comes from, in order: `--model-dir`, `SWARM_MODEL_DIR`, a `model`
/// directory beside the binary, `~/.swarm/aligner/models/embed`. The first that exists wins;
/// with none, the error names every place looked at.
pub fn model_dir(flag: Option<&Path>, home: &Home) -> Result<PathBuf, String> {
    let mut tried = Vec::new();
    if let Some(p) = flag {
        if p.join("manifest.json").is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!("--model-dir {} has no manifest.json", p.display()));
    }
    if let Some(p) = std::env::var_os("SWARM_MODEL_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(p);
        if p.join("manifest.json").is_file() {
            return Ok(p);
        }
        return Err(format!("SWARM_MODEL_DIR={} has no manifest.json", p.display()));
    }
    if let Some(beside) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("model"))) {
        if beside.join("manifest.json").is_file() {
            return Ok(beside);
        }
        tried.push(beside);
    }
    let installed = home.installed_model();
    if installed.join("manifest.json").is_file() {
        return Ok(installed);
    }
    tried.push(installed);
    Err(format!(
        "no embedding model directory found (looked at --model-dir, SWARM_MODEL_DIR, {})",
        tried.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
    ))
}

/// A path as the classification rules and the Python aligner write it: absolute, `/`-separated.
pub fn key_of(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The user's home directory (`HOME`, else `USERPROFILE`), resolved; `None` if neither is set.
pub fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(|h| resolve(Path::new(&h)))
}

/// The name a source root goes by off the device (RFC 0002 §10): its own folder name, or `~`
/// when it is the home directory or above it (or has no name), since an absolute path such as
/// `/home/<user>` names the user. Contract: `swarm_contracts.retrieve.RetrievedChunk.source`.
pub fn root_label(root: &Path, home: Option<&Path>) -> String {
    if home.is_some_and(|h| h.starts_with(root)) {
        return "~".to_string();
    }
    root.file_name().map_or_else(|| "~".to_string(), |n| n.to_string_lossy().into_owned())
}

/// A result's `source` as it leaves the node: `<root label>/<path under the root>`,
/// `/`-separated, never absolute.
pub fn wire_source(root: &Path, rel_path: &str, home: Option<&Path>) -> String {
    let rel = rel_path.replace('\\', "/");
    format!("{}/{}", root_label(root, home), rel.trim_start_matches('/'))
}

/// `path` made absolute and resolved (symlinks, `..`), or as given if that fails.
pub fn resolve(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_leave_the_node_relative_and_never_name_the_home_directory() {
        let home = Path::new("/home/alice");
        assert_eq!(wire_source(Path::new("/home/alice/Projects"), "q3/plan.pdf", Some(home)), "Projects/q3/plan.pdf");
        assert_eq!(wire_source(Path::new("/home/alice"), "notes.txt", Some(home)), "~/notes.txt");
        assert_eq!(wire_source(Path::new("/home"), "alice/notes.txt", Some(home)), "~/alice/notes.txt");
        assert_eq!(wire_source(Path::new("/"), "srv/x.csv", Some(home)), "~/srv/x.csv");
        assert_eq!(wire_source(Path::new("/srv/data"), "a\\b.txt", Some(home)), "data/a/b.txt");
        assert_eq!(wire_source(Path::new("/home/alicebob"), "x.md", Some(home)), "alicebob/x.md");
        assert_eq!(root_label(Path::new("/home/alice/Projects"), None), "Projects");
    }
}
