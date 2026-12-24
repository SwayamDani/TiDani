//! `.swarmignore`: gitignore-style patterns for files the node never reads, in the node's home
//! (`~/.swarm/aligner/.swarmignore`), created with the Python aligner's defaults. Patterns
//! apply to paths relative to whichever source root is walked.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// The defaults the Python aligner writes (`ignore/swarm_ignore.py`).
pub const DEFAULT_PATTERNS: &[&str] = &[
    "node_modules/",
    ".git/",
    "__pycache__/",
    ".venv/",
    "venv/",
    "*.pyc",
    "*.pyo",
    "dist/",
    "build/",
    ".next/",
    "target/",
    "*.log",
    ".cache/",
    ".swarm/",
    "~$*",
    "*.tmp",
    "*.swp",
    "*.bak",
    "*.crdownload",
    "*.part",
    "Thumbs.db",
    ".DS_Store",
    "desktop.ini",
];

const HEADER: &str = "# .swarmignore — gitignore-style patterns for files the aligner should never index.\n\
# Edit freely: add patterns to exclude more, delete lines to stop excluding them.\n\
# This file is the only source of exclusions — nothing is hardcoded.\n";

struct Loaded {
    raw: String,
    matcher: Gitignore,
}

/// The live matcher; [`SwarmIgnore::save`] replaces it for every caller at once.
pub struct SwarmIgnore {
    file: PathBuf,
    loaded: RwLock<Loaded>,
}

impl std::fmt::Debug for SwarmIgnore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwarmIgnore").field("file", &self.file).finish()
    }
}

fn build(raw: &str) -> Gitignore {
    let mut b = GitignoreBuilder::new("/");
    for line in raw.lines() {
        let _ = b.add_line(None, line);
    }
    b.build().unwrap_or_else(|_| Gitignore::empty())
}

impl SwarmIgnore {
    /// Loads `file`, writing the defaults first if it does not exist.
    pub fn load(file: PathBuf) -> std::io::Result<SwarmIgnore> {
        if !file.exists() {
            if let Some(d) = file.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(&file, format!("{HEADER}{}\n", DEFAULT_PATTERNS.join("\n")))?;
        }
        let raw = std::fs::read_to_string(&file)?;
        let matcher = build(&raw);
        Ok(SwarmIgnore { file, loaded: RwLock::new(Loaded { raw, matcher }) })
    }

    /// A matcher that ignores nothing.
    pub fn empty() -> SwarmIgnore {
        SwarmIgnore {
            file: PathBuf::new(),
            loaded: RwLock::new(Loaded { raw: String::new(), matcher: Gitignore::empty() }),
        }
    }

    /// The file's text.
    pub fn raw(&self) -> String {
        self.loaded.read().unwrap_or_else(|e| e.into_inner()).raw.clone()
    }

    /// Replaces the file and the matcher.
    pub fn save(&self, content: &str) -> std::io::Result<String> {
        std::fs::write(&self.file, content)?;
        let raw = std::fs::read_to_string(&self.file)?;
        let matcher = build(&raw);
        let mut l = self.loaded.write().unwrap_or_else(|e| e.into_inner());
        *l = Loaded { raw: raw.clone(), matcher };
        Ok(raw)
    }

    /// Whether `rel` (relative to a source root, `/`-separated) is ignored, by itself or by a
    /// directory above it.
    pub fn is_ignored(&self, rel: &str, is_dir: bool) -> bool {
        let l = self.loaded.read().unwrap_or_else(|e| e.into_inner());
        let p = Path::new("/").join(rel);
        l.matcher.matched_path_or_any_parents(&p, is_dir).is_ignore()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let ig = SwarmIgnore::load(dir.path().join(".swarmignore")).unwrap();
        assert!(ig.is_ignored("a/node_modules/x.js", false));
        assert!(ig.is_ignored("notes.txt.tmp", false));
        assert!(ig.is_ignored("~$report.docx", false));
        assert!(!ig.is_ignored("notes/report.docx", false));
        ig.save("*.docx\n").unwrap();
        assert!(ig.is_ignored("notes/report.docx", false));
        assert!(!ig.is_ignored("a/node_modules/x.js", false));
    }
}
