//! The watch sources: `sources.json`, `{"sources": [{"id", "path", "kind"}]}`, the format the
//! Python aligner and the agent write. The agent rewrites the file; the node re-reads it.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::paths::{key_of, resolve};

/// File or directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// One file.
    File,
    /// A directory tree.
    Directory,
}

impl Kind {
    /// The wire word.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Directory => "directory",
        }
    }
}

/// One watch source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    /// A UUID, stable across restarts.
    pub id: String,
    /// Absolute posix path.
    pub path: String,
    /// What it is.
    pub kind: Kind,
}

impl Source {
    /// The path on disk.
    pub fn path_buf(&self) -> PathBuf {
        PathBuf::from(&self.path)
    }

    /// The directory the index records as this source's root: the directory itself, or a
    /// file's parent (the file is then the only path admitted under it).
    pub fn root(&self) -> PathBuf {
        match self.kind {
            Kind::Directory => self.path_buf(),
            Kind::File => self.path_buf().parent().map(Path::to_path_buf).unwrap_or_else(|| self.path_buf()),
        }
    }

    /// For a file source, its name under [`Source::root`].
    pub fn only_file(&self) -> Option<String> {
        match self.kind {
            Kind::Directory => None,
            Kind::File => self.path_buf().file_name().map(|n| n.to_string_lossy().to_string()),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SourcesFile {
    #[serde(default)]
    sources: Vec<Source>,
}

/// Why a source was not added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddError {
    /// The path does not exist.
    NotFound(String),
    /// It overlaps a source already registered: `reason` is `inside_existing`,
    /// `contains_existing` or `duplicate`, as in Python.
    Conflict {
        /// The message.
        message: String,
        /// The kind of overlap.
        reason: &'static str,
        /// The source it overlaps.
        existing_path: String,
    },
    /// The file could not be written.
    Io(String),
}

/// The registry, backed by the file.
#[derive(Debug)]
pub struct Registry {
    file: PathBuf,
    lock: Mutex<()>,
}

fn is_within(child: &str, parent: &str) -> bool {
    child == parent || child.starts_with(&format!("{}/", parent.trim_end_matches('/')))
}

impl Registry {
    /// The registry in `file` (created empty when missing).
    pub fn open(file: PathBuf) -> std::io::Result<Registry> {
        if !file.exists() {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&file, "{\"sources\": []}")?;
        }
        Ok(Registry { file, lock: Mutex::new(()) })
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every source, as the file says now. Unreadable entries are left out; paths are
    /// normalised (`\` to `/`) and a file/directory kind that no longer matches the disk is
    /// corrected, as `WatchSource.from_dict` does.
    pub fn list(&self) -> Vec<Source> {
        let _g = self.guard();
        self.read()
    }

    fn read(&self) -> Vec<Source> {
        let Ok(text) = std::fs::read_to_string(&self.file) else { return Vec::new() };
        let Ok(parsed) = serde_json::from_str::<SourcesFile>(&text) else { return Vec::new() };
        parsed
            .sources
            .into_iter()
            .map(|mut s| {
                s.path = s.path.replace('\\', "/");
                let p = Path::new(&s.path);
                if s.kind == Kind::File && p.is_dir() {
                    s.kind = Kind::Directory;
                } else if s.kind == Kind::Directory && p.is_file() {
                    s.kind = Kind::File;
                }
                s
            })
            .collect()
    }

    fn write(&self, sources: &[Source]) -> Result<(), String> {
        let body =
            serde_json::to_string_pretty(&serde_json::json!({ "sources": sources })).map_err(|e| e.to_string())?;
        let tmp = self.file.with_extension("json.tmp");
        std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.file).map_err(|e| e.to_string())
    }

    /// Registers `path` (resolved to an absolute path). An overlap with a registered source
    /// is refused, as Python refuses it.
    pub fn add(&self, path: &Path) -> Result<Source, AddError> {
        if !path.exists() {
            return Err(AddError::NotFound(format!("Path does not exist: {}", path.display())));
        }
        let resolved = resolve(path);
        let key = key_of(&resolved);
        let kind = if resolved.is_file() { Kind::File } else { Kind::Directory };
        let _g = self.guard();
        let mut all = self.read();
        for s in &all {
            let (reason, message) = if s.path == key {
                ("duplicate", format!("{key} is already shared"))
            } else if is_within(&key, &s.path) {
                ("inside_existing", format!("{key} is inside {} which is already shared", s.path))
            } else if is_within(&s.path, &key) {
                ("contains_existing", format!("{key} contains {} which is already shared", s.path))
            } else {
                continue;
            };
            return Err(AddError::Conflict { message, reason, existing_path: s.path.clone() });
        }
        let source = Source { id: uuid::Uuid::new_v4().to_string(), path: key, kind };
        all.push(source.clone());
        self.write(&all).map_err(AddError::Io)?;
        Ok(source)
    }

    /// Removes the source with this id.
    pub fn remove(&self, id: &str) -> Result<Option<Source>, String> {
        let _g = self.guard();
        let mut all = self.read();
        let Some(pos) = all.iter().position(|s| s.id == id) else { return Ok(None) };
        let removed = all.remove(pos);
        self.write(&all)?;
        Ok(Some(removed))
    }

    /// The source registered at `path` (compared resolved and as written).
    pub fn find_by_path(&self, path: &str) -> Option<Source> {
        let written = path.replace('\\', "/");
        let resolved = key_of(&resolve(Path::new(path)));
        self.list().into_iter().find(|s| s.path == written || s.path == resolved)
    }

    /// The source whose tree holds `path`, and the path relative to its root.
    pub fn locate(&self, path: &Path) -> Option<(Source, String)> {
        let key = key_of(path);
        for s in self.list() {
            let root = key_of(&s.root());
            if let Some(only) = s.only_file() {
                if key == s.path {
                    return Some((s, only));
                }
                continue;
            }
            if let Some(rel) = key.strip_prefix(&format!("{}/", root.trim_end_matches('/'))) {
                return Some((s, rel.to_string()));
            }
        }
        None
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn add_refuses_overlaps_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("sub")).unwrap();
        let reg = Registry::open(dir.path().join("sources.json")).unwrap();
        let s = reg.add(&data).unwrap();
        assert_eq!(s.kind, Kind::Directory);
        assert!(matches!(reg.add(&data.join("sub")), Err(AddError::Conflict { reason: "inside_existing", .. })));
        assert!(matches!(reg.add(&data), Err(AddError::Conflict { reason: "duplicate", .. })));
        assert!(matches!(reg.add(dir.path()), Err(AddError::Conflict { reason: "contains_existing", .. })));
        assert_eq!(reg.list(), vec![s.clone()]);
        let f = data.join("sub/a.txt");
        std::fs::write(&f, "x").unwrap();
        let (found, rel) = reg.locate(&resolve(&f)).unwrap();
        assert_eq!((found.id.as_str(), rel.as_str()), (s.id.as_str(), "sub/a.txt"));
        assert_eq!(reg.remove(&s.id).unwrap().unwrap().id, s.id);
        assert!(reg.list().is_empty());
    }
}
