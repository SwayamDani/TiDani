//! The registry of files that are not copied into DuckDB: small files kept
//! as saved decisions (re-read at query time), and files that were skipped
//! or failed. It is a small SQLite file beside the DuckDB store, so a node
//! whose spreadsheets are all small never creates the DuckDB file, whose
//! fixed cost (a few 64 KiB blocks per table and for the registry) would
//! otherwise exceed the files themselves.
//!
//! Rollback journal, not WAL: writes are one short transaction per file, and
//! nothing is left beside the file between them.

use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use secrets::{purpose, StoreKey};

use crate::error::{Error, KeyProblem, Result};
use crate::reread::{Identity, ReplayPlan};
use crate::store::{FileStatus, TableInfo, FORMAT_VERSION};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS files (
    source_id INTEGER NOT NULL, rel_path TEXT NOT NULL, file_tag TEXT NOT NULL, level INTEGER NOT NULL,
    size INTEGER NOT NULL, mtime_ns INTEGER NOT NULL, content_hash TEXT NOT NULL,
    status TEXT NOT NULL, reason TEXT, warnings TEXT NOT NULL, path TEXT NOT NULL, plan BLOB,
    PRIMARY KEY (source_id, rel_path)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS tables (
    table_name TEXT PRIMARY KEY, source_id INTEGER NOT NULL, rel_path TEXT NOT NULL,
    level INTEGER NOT NULL, info BLOB NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS tables_by_file ON tables (source_id, rel_path);
";

/// A file the registry holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SmallFile {
    pub source_id: i64,
    pub rel_path: String,
    pub file_tag: String,
    pub level: i64,
    pub identity: Identity,
    pub status: FileStatus,
    pub warnings: Vec<String>,
    /// Where the file was read from (absolute).
    pub path: String,
    /// Saved decisions, for an indexed file.
    pub plan: Option<ReplayPlan>,
}

pub(crate) struct Registry {
    conn: Mutex<Connection>,
}

fn json<T: serde::Serialize>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|e| Error::Meta(e.to_string()))
}

fn unjson<T: serde::de::DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_str(s).map_err(|e| Error::Meta(e.to_string()))
}

/// Cards and plans are JSON compressed with zstd: they are most of the
/// registry, and repetitive (measured: a small sheet's card and plan are
/// several times the sheet itself as plain JSON).
fn pack<T: serde::Serialize>(v: &T) -> Result<Vec<u8>> {
    let j = serde_json::to_vec(v).map_err(|e| Error::Meta(e.to_string()))?;
    zstd::encode_all(&j[..], 9).map_err(Error::Io)
}

fn unpack<T: serde::de::DeserializeOwned>(b: &[u8]) -> Result<T> {
    let j = zstd::decode_all(b).map_err(Error::Io)?;
    serde_json::from_slice(&j).map_err(|e| Error::Meta(e.to_string()))
}

fn status_parts(s: &FileStatus) -> (&'static str, Option<&str>) {
    match s {
        FileStatus::Indexed => ("indexed", None),
        FileStatus::Skipped(r) => ("skipped", Some(r)),
        FileStatus::Failed(r) => ("failed", Some(r)),
    }
}

pub(crate) fn status_of(s: &str, reason: Option<String>) -> FileStatus {
    match s {
        "indexed" => FileStatus::Indexed,
        "skipped" => FileStatus::Skipped(reason.unwrap_or_default()),
        _ => FileStatus::Failed(reason.unwrap_or_default()),
    }
}

/// Whether an existing, non-empty file starts as plaintext SQLite; `None` when there is
/// nothing to look at (a new file).
fn is_plaintext_sqlite(path: &Path) -> Option<bool> {
    use std::io::Read;
    let mut head = [0u8; 16];
    let mut f = std::fs::File::open(path).ok()?;
    let n = f.read(&mut head).ok()?;
    (n == 16).then(|| &head == b"SQLite format 3\0")
}

impl Registry {
    /// Open (or create) the registry. With a `key` the file is SQLCipher: the raw-key pragma
    /// is the first statement on the connection, the key is checked by reading the schema,
    /// and temporary tables and indices stay in memory. A plaintext file opened with a key,
    /// an encrypted one without, or the wrong key, is a typed [`KeyProblem`].
    pub(crate) fn open(path: &Path, key: Option<&StoreKey>) -> Result<Registry> {
        if let Some(plain) = is_plaintext_sqlite(path) {
            match (plain, key.is_some()) {
                (true, true) => return Err(Error::Key(KeyProblem::NotEncrypted)),
                (false, false) => return Err(Error::Key(KeyProblem::KeyRequired)),
                _ => {}
            }
        }
        let conn = Connection::open(path)?;
        if let Some(k) = key {
            let pragma = k.derive(purpose::TABULAR_REGISTRY).sqlcipher_pragma();
            conn.execute_batch(&pragma)?;
            // The page size is not in an encrypted header: say it on every open.
            conn.execute_batch("PRAGMA cipher_page_size = 1024; PRAGMA temp_store = MEMORY;")?;
            if conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).is_err() {
                return Err(Error::Key(KeyProblem::WrongKey));
            }
        }
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        // 1 KiB pages (set before the first table exists): the empty registry is a
        // few pages, and a file's compressed card rarely needs a 4 KiB overflow page.
        conn.execute_batch("PRAGMA page_size = 1024; PRAGMA journal_mode = DELETE; PRAGMA synchronous = FULL;")?;
        conn.execute_batch(SCHEMA)?;
        let v: Option<String> =
            conn.query_row("SELECT value FROM meta WHERE key = 'format'", [], |r| r.get(0)).optional()?;
        match v {
            None => {
                conn.execute("INSERT INTO meta VALUES ('format', ?1)", [FORMAT_VERSION])?;
            }
            Some(v) if v == FORMAT_VERSION => {}
            Some(v) => {
                return Err(Error::Meta(format!("registry format {v}, this build reads {FORMAT_VERSION}: rebuild it")))
            }
        }
        Ok(Registry { conn: Mutex::new(conn) })
    }

    fn with<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut c = self.conn.lock().map_err(|_| Error::Meta("registry lock poisoned".into()))?;
        f(&mut c)
    }

    pub(crate) fn tag_of(&self, source_id: i64, rel_path: &str) -> Result<Option<String>> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT file_tag FROM files WHERE source_id = ?1 AND rel_path = ?2",
                params![source_id, rel_path],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    pub(crate) fn tag_used(&self, tag: &str) -> Result<bool> {
        self.with(|c| {
            Ok(c.query_row("SELECT count(*) FROM files WHERE file_tag = ?1", [tag], |r| r.get::<_, i64>(0))? > 0)
        })
    }

    /// Replace a file's row and tables in one transaction.
    pub(crate) fn replace(&self, f: &SmallFile, infos: &[TableInfo]) -> Result<()> {
        let warnings = json(&f.warnings)?;
        let plan = f.plan.as_ref().map(pack).transpose()?;
        let infos: Vec<(&TableInfo, Vec<u8>)> = infos.iter().map(|i| pack(i).map(|j| (i, j))).collect::<Result<_>>()?;
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM tables WHERE source_id = ?1 AND rel_path = ?2", params![f.source_id, f.rel_path])?;
            tx.execute("DELETE FROM files WHERE source_id = ?1 AND rel_path = ?2", params![f.source_id, f.rel_path])?;
            let (status, reason) = status_parts(&f.status);
            tx.execute(
                "INSERT INTO files VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    f.source_id,
                    f.rel_path,
                    f.file_tag,
                    f.level,
                    f.identity.size as i64,
                    f.identity.mtime_ns,
                    f.identity.hash,
                    status,
                    reason,
                    warnings,
                    f.path,
                    plan
                ],
            )?;
            for (i, j) in &infos {
                tx.execute(
                    "INSERT INTO tables VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![i.table, f.source_id, f.rel_path, i.level, j],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub(crate) fn remove(&self, source_id: i64, rel_path: &str) -> Result<bool> {
        self.with(|c| {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM tables WHERE source_id = ?1 AND rel_path = ?2", params![source_id, rel_path])?;
            let n =
                tx.execute("DELETE FROM files WHERE source_id = ?1 AND rel_path = ?2", params![source_id, rel_path])?;
            tx.commit()?;
            Ok(n > 0)
        })
    }

    pub(crate) fn set_level(&self, source_id: i64, rel_path: &str, level: i64) -> Result<bool> {
        self.with(|c| {
            let tx = c.transaction()?;
            let n = tx.execute(
                "UPDATE files SET level = ?1 WHERE source_id = ?2 AND rel_path = ?3",
                params![level, source_id, rel_path],
            )?;
            let infos: Vec<Vec<u8>> = {
                let mut st = tx.prepare("SELECT info FROM tables WHERE source_id = ?1 AND rel_path = ?2")?;
                let rows = st.query_map(params![source_id, rel_path], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for j in infos {
                let mut info: TableInfo = unpack(&j)?;
                info.level = level;
                tx.execute(
                    "UPDATE tables SET level = ?1, info = ?2 WHERE table_name = ?3",
                    params![level, pack(&info)?, info.table],
                )?;
            }
            tx.commit()?;
            Ok(n > 0)
        })
    }

    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(SmallFile, Option<Vec<u8>>, String)> {
        let status: String = r.get(7)?;
        let reason: Option<String> = r.get(8)?;
        Ok((
            SmallFile {
                source_id: r.get(0)?,
                rel_path: r.get(1)?,
                file_tag: r.get(2)?,
                level: r.get(3)?,
                identity: Identity { size: r.get::<_, i64>(4)? as u64, mtime_ns: r.get(5)?, hash: r.get(6)? },
                status: status_of(&status, reason),
                warnings: Vec::new(),
                path: r.get(10)?,
                plan: None,
            },
            r.get(11)?,
            r.get(9)?,
        ))
    }

    fn decode(t: (SmallFile, Option<Vec<u8>>, String)) -> Result<SmallFile> {
        let (mut f, plan, warnings) = t;
        f.plan = plan.as_deref().map(unpack).transpose()?;
        f.warnings = unjson(&warnings)?;
        Ok(f)
    }

    const COLS: &'static str =
        "source_id, rel_path, file_tag, level, size, mtime_ns, content_hash, status, reason, warnings, path, plan";

    pub(crate) fn files(&self) -> Result<Vec<SmallFile>> {
        self.with(|c| {
            let mut st = c.prepare(&format!("SELECT {} FROM files ORDER BY source_id, rel_path", Self::COLS))?;
            let rows = st.query_map([], Self::row)?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().map(Self::decode).collect()
        })
    }

    pub(crate) fn file(&self, source_id: i64, rel_path: &str) -> Result<Option<SmallFile>> {
        self.with(|c| {
            let r = c
                .query_row(
                    &format!("SELECT {} FROM files WHERE source_id = ?1 AND rel_path = ?2", Self::COLS),
                    params![source_id, rel_path],
                    Self::row,
                )
                .optional()?;
            r.map(Self::decode).transpose()
        })
    }

    /// Table infos at or below `max_level` (and named `name`, when given).
    pub(crate) fn infos(&self, max_level: i64, name: Option<&str>) -> Result<Vec<TableInfo>> {
        self.with(|c| {
            let mut out = Vec::new();
            let rows: Vec<Vec<u8>> = match name {
                Some(n) => {
                    let mut st =
                        c.prepare("SELECT info FROM tables WHERE table_name = ?1 AND level <= ?2 ORDER BY table_name")?;
                    let r = st.query_map(params![n, max_level], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
                    r
                }
                None => {
                    let mut st = c.prepare("SELECT info FROM tables WHERE level <= ?1 ORDER BY table_name")?;
                    let r = st.query_map(params![max_level], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
                    r
                }
            };
            for j in rows {
                out.push(unpack(&j)?);
            }
            Ok(out)
        })
    }

    /// Names of a file's tables.
    pub(crate) fn table_names(&self, source_id: i64, rel_path: &str) -> Result<Vec<String>> {
        self.with(|c| {
            let mut st =
                c.prepare("SELECT table_name FROM tables WHERE source_id = ?1 AND rel_path = ?2 ORDER BY table_name")?;
            let r = st.query_map(params![source_id, rel_path], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            Ok(r)
        })
    }
}
