//! Opening the database, the single writer and the pool of readers.
//!
//! Concurrency model: SQLite in WAL mode. One writer connection behind a
//! mutex (one write transaction at a time, which is all SQLite allows anyway)
//! and a bounded pool of read-only connections. A reader works on a snapshot
//! and is never blocked by the writer; the writer is never blocked by readers.
//! The only shared cost is the WAL checkpoint, which runs in passive mode
//! (it never waits for readers) on the writer's thread.

use crate::error::{Error, Result};
use crate::hash::{random_key, TextHasher};
use crate::keyword::{Fts5Keyword, KeywordIndex};
use crate::schema::{self, key};
use crate::tokenize::Tokenizer;
use crate::vectors::{VectorConfig, VectorStore};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use secrets::{purpose, StoreKey};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// Tunables. The defaults keep memory bounded regardless of corpus size:
/// page caches are fixed, nothing is memory-mapped, and the number of reader
/// connections is capped.
#[derive(Clone)]
pub struct Options {
    /// Page cache of the writer connection, KiB.
    pub writer_cache_kib: i64,
    /// Page cache of each reader connection, KiB.
    pub reader_cache_kib: i64,
    /// Most reader connections open at once; further readers wait.
    pub max_readers: usize,
    /// Bytes of the database to memory-map per connection (0 = none).
    pub mmap_bytes: i64,
    /// Pages in the WAL before a passive checkpoint.
    pub wal_autocheckpoint: i64,
    /// WAL size at which the writer, after a commit, waits for in-flight
    /// reads to finish and truncates the WAL. Passive checkpoints alone never
    /// reset the WAL while some reader is always active (under looping
    /// readers the WAL grows without bound during ingestion).
    pub wal_truncate_bytes: u64,
    /// The keyword index implementation.
    pub keyword: Arc<dyn KeywordIndex>,
    /// The embedding model and vector layout, or `None` for an index without
    /// vectors. Recorded when the index is created; opening it with another
    /// model, dimension or quantisation (or without vectors) fails with
    /// [`Error::Incompatible`] (RFC 0002 §6.3).
    pub vectors: Option<VectorConfig>,
    /// The node's master key, or `None` for a plaintext index. With a key
    /// `index.db` (and its WAL) is SQLCipher-encrypted under
    /// `key.derive(purpose::INDEX_DB)` and the vector files' code regions
    /// under keys derived from `purpose::VECTORS` (README, "At rest"). An
    /// index is either keyed or not for life: opening it the other way, or
    /// with another key, fails with [`Error::Incompatible`] (`what` is
    /// `"encryption"`); the caller rebuilds, as for any other incompatibility.
    pub key: Option<StoreKey>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            writer_cache_kib: 8 * 1024,
            reader_cache_kib: 4 * 1024,
            max_readers: 4,
            mmap_bytes: 0,
            wal_autocheckpoint: 1000,
            wal_truncate_bytes: 32 * 1024 * 1024,
            keyword: Arc::new(Fts5Keyword::default()),
            vectors: None,
            key: None,
        }
    }
}

pub(crate) struct Inner {
    pub(crate) path: PathBuf,
    pub(crate) tok: Arc<dyn Tokenizer>,
    pub(crate) kw: Arc<dyn KeywordIndex>,
    pub(crate) hasher: TextHasher,
    pub(crate) opts: Options,
    pub(crate) vectors: Option<VectorStore>,
    writer: Mutex<Connection>,
    /// When the writer last tried to truncate an oversized WAL (ms since the
    /// epoch); attempts are spaced so busy readers cannot tax every commit.
    pub(crate) last_truncate_ms: std::sync::atomic::AtomicU64,
    pool: Mutex<Pool>,
    pool_cv: Condvar,
}

/// Reader connections, handed out first come, first served: without the
/// ticket order a thread that returns a connection and asks again at once
/// can starve the threads already waiting (measured: half-second waits).
struct Pool {
    idle: Vec<Connection>,
    open: usize,
    next_ticket: u64,
    serving: u64,
    /// Set while the writer resets an oversized WAL: new reads wait until
    /// the reads already running finish and the WAL is truncated.
    gate: bool,
}

/// The index store. Cheap to clone; all clones share one writer and one pool.
#[derive(Clone)]
pub struct Index {
    pub(crate) inner: Arc<Inner>,
}

fn configure(conn: &Connection, cache_kib: i64, mmap: i64, keyed: bool) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    // SQLCipher does not reliably encrypt the temporary files SQLite spills
    // sorts and indexes into, so a keyed index keeps them in memory (they
    // are bounded by the queries' own sizes). SQLCipher also disables mmap
    // for the database file (`mmap_size` has no effect; it is 0 by default).
    let temp = if keyed { "MEMORY" } else { "FILE" };
    conn.execute_batch(&format!(
        "PRAGMA cache_size = -{cache_kib};
         PRAGMA mmap_size = {mmap};
         PRAGMA temp_store = {temp};
         PRAGMA foreign_keys = OFF;"
    ))?;
    Ok(())
}

/// The error for a file that does not open under the key situation it was
/// given (no key for an encrypted file, a key for a plaintext one, or the
/// wrong key). Says which, from the file's first bytes; never the key.
pub(crate) fn encryption_mismatch(path: &Path, keyed: bool) -> Error {
    use std::io::Read;
    let mut head = [0u8; 16];
    let plain =
        std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head == b"SQLite format 3\0";
    let (found, expected) = match (keyed, plain) {
        (true, true) => ("plaintext", "encrypted"),
        (true, false) => ("encrypted under another key, or damaged", "the node's key"),
        (false, _) => ("encrypted", "plaintext"),
    };
    Error::Incompatible {
        path: path.display().to_string(),
        what: "encryption",
        found: found.into(),
        expected: expected.into(),
    }
}

/// Keys a fresh connection (this must be its first statement) and checks
/// that the file reads under it.
fn unlock(conn: &Connection, path: &Path, key: Option<&StoreKey>) -> Result<()> {
    if let Some(k) = key {
        let pragma = k.derive(purpose::INDEX_DB).sqlcipher_pragma();
        // The statement holds the key: report nothing of the driver's error.
        conn.execute_batch(&pragma).map_err(|_| Error::Invalid("could not apply the index key".into()))?;
    }
    match conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)) {
        Ok(_) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::NotADatabase => {
            Err(encryption_mismatch(path, key.is_some()))
        }
        Err(e) => Err(e.into()),
    }
}

impl Index {
    /// Opens the index at `path`, creating it if the file does not exist.
    ///
    /// Fails with [`Error::Incompatible`] when the file was built under another
    /// format version, tokenizer version or keyword backend: the caller builds
    /// a new index beside it and swaps (RFC 0002 §2.4).
    pub fn open(path: impl AsRef<Path>, tok: Arc<dyn Tokenizer>, opts: Options) -> Result<Index> {
        let path = path.as_ref().to_path_buf();
        let fresh = !path.exists();
        let conn = Connection::open(&path)?;
        unlock(&conn, &path, opts.key.as_ref())?;
        let kw = opts.keyword.clone();
        kw.prepare_connection(&conn)?;
        let p = path.display().to_string();
        if fresh {
            // auto_vacuum must be chosen before the first table exists.
            conn.execute_batch("PRAGMA page_size = 4096; PRAGMA auto_vacuum = INCREMENTAL;")?;
        }
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        conn.execute_batch(&format!(
            "PRAGMA wal_autocheckpoint = {}; PRAGMA journal_size_limit = {};",
            opts.wal_autocheckpoint,
            // Below the truncation threshold, so a WAL that a passive
            // checkpoint managed to reset never looks oversized.
            opts.wal_truncate_bytes / 2
        ))?;
        configure(&conn, opts.writer_cache_kib, opts.mmap_bytes, opts.key.is_some())?;
        let has_meta: bool =
            conn.query_row("SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = 'meta'", [], |r| {
                r.get::<_, i64>(0)
            })? > 0;
        if !has_meta {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(schema::DDL)?;
            kw.create(&tx)?;
            schema::set_meta(&tx, key::FORMAT_VERSION, schema::FORMAT_VERSION)?;
            schema::set_meta(&tx, key::TOKENIZER_VERSION, tok.version())?;
            schema::set_meta(&tx, key::KEYWORD_BACKEND, kw.backend())?;
            schema::set_meta(&tx, key::TEXT_HASH_KEY, random_key().to_vec())?;
            schema::set_meta(&tx, key::NEXT_SLOT, 0i64)?;
            schema::set_meta(&tx, key::LEX_DOCS, 0i64)?;
            schema::set_meta(&tx, key::LEX_LEN, 0i64)?;
            schema::set_meta(&tx, key::BAND_CHANGES, 0i64)?;
            tx.commit()?;
        }
        schema::expect_meta(&conn, &p, key::FORMAT_VERSION, &schema::FORMAT_VERSION.to_string())?;
        schema::expect_meta(&conn, &p, key::TOKENIZER_VERSION, tok.version())?;
        schema::expect_meta(&conn, &p, key::KEYWORD_BACKEND, kw.backend())?;
        check_model(&conn, &p, opts.vectors.as_ref())?;
        let vectors = match &opts.vectors {
            Some(cfg) => Some(VectorStore::open(&path, cfg.clone(), &conn, opts.key.as_ref())?),
            None => None,
        };
        let key_bytes: Vec<u8> =
            schema::get_meta(&conn, key::TEXT_HASH_KEY)?.ok_or(Error::NotFound("text hash key"))?;
        let key: [u8; 32] = key_bytes.try_into().map_err(|_| Error::Invalid("text hash key length".into()))?;
        Ok(Index {
            inner: Arc::new(Inner {
                path,
                tok,
                kw,
                hasher: TextHasher::new(key),
                opts,
                vectors,
                writer: Mutex::new(conn),
                last_truncate_ms: std::sync::atomic::AtomicU64::new(0),
                pool: Mutex::new(Pool { gate: false, idle: Vec::new(), open: 0, next_ticket: 0, serving: 0 }),
                pool_cv: Condvar::new(),
            }),
        })
    }
}

/// The stored model identity must equal the configured one (§6.3). An index
/// without texts takes the configured identity; anything else that differs
/// is refused, including opening a vector index without vectors and the
/// reverse.
fn check_model(conn: &Connection, path: &str, cfg: Option<&VectorConfig>) -> Result<()> {
    let stored: Option<String> = schema::get_meta(conn, key::MODEL_ID)?;
    let texts: i64 = conn.query_row("SELECT count(*) FROM texts", [], |r| r.get(0))?;
    match (cfg, stored) {
        (None, None) => Ok(()),
        (None, Some(m)) => Err(Error::Incompatible {
            path: path.into(),
            what: "model_id",
            found: m,
            expected: "an index without vectors".into(),
        }),
        (Some(c), None) if texts == 0 => {
            let tx = conn.unchecked_transaction()?;
            schema::set_meta(&tx, key::MODEL_ID, c.model_id.as_str())?;
            schema::set_meta(&tx, key::MODEL_REV, c.model_rev.as_str())?;
            schema::set_meta(&tx, key::DIM, c.dim as i64)?;
            schema::set_meta(&tx, key::QUANTISATION, c.quantisation())?;
            tx.commit()?;
            Ok(())
        }
        (Some(_), None) => Err(Error::Incompatible {
            path: path.into(),
            what: "model_id",
            found: "missing (built without vectors)".into(),
            expected: "a vector index".into(),
        }),
        (Some(c), Some(_)) => {
            schema::expect_meta(conn, path, key::MODEL_ID, &c.model_id)?;
            schema::expect_meta(conn, path, key::MODEL_REV, &c.model_rev)?;
            schema::expect_meta(conn, path, key::DIM, &c.dim.to_string())?;
            schema::expect_meta(conn, path, key::QUANTISATION, &c.quantisation())
        }
    }
}

impl Inner {
    /// Holds new reads back while `f` runs (see `Pool::gate`).
    pub(crate) fn with_reads_paused<T>(&self, f: impl FnOnce() -> T) -> T {
        self.pool.lock().unwrap_or_else(|p| p.into_inner()).gate = true;
        let r = f();
        self.pool.lock().unwrap_or_else(|p| p.into_inner()).gate = false;
        self.pool_cv.notify_all();
        r
    }

    pub(crate) fn wal_bytes(&self) -> u64 {
        let mut w = self.path.as_os_str().to_owned();
        w.push("-wal");
        std::fs::metadata(PathBuf::from(w)).map(|m| m.len()).unwrap_or(0)
    }
}

impl Index {
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    pub fn tokenizer(&self) -> &Arc<dyn Tokenizer> {
        &self.inner.tok
    }

    /// Whether this index keeps the 4-bit hot tier (RFC 0002 §3.9).
    pub fn has_hot_tier(&self) -> bool {
        self.inner.vectors.as_ref().is_some_and(|v| v.cfg.hot.is_some())
    }

    /// The single writer. Blocks while another thread holds it.
    pub fn writer(&self) -> Writer<'_> {
        let guard = self.inner.writer.lock().unwrap_or_else(|p| p.into_inner());
        Writer { conn: guard, inner: &self.inner }
    }

    /// A reader from the pool. Blocks while `max_readers` are in use.
    pub fn reader(&self) -> Result<Reader<'_>> {
        let mut pool = self.inner.pool.lock().unwrap_or_else(|p| p.into_inner());
        let ticket = pool.next_ticket;
        pool.next_ticket += 1;
        loop {
            if pool.serving == ticket && !pool.gate {
                if let Some(c) = pool.idle.pop() {
                    pool.serving += 1;
                    drop(pool);
                    self.inner.pool_cv.notify_all();
                    return Ok(Reader { conn: Some(c), inner: &self.inner });
                }
                if pool.open < self.inner.opts.max_readers.max(1) {
                    pool.open += 1;
                    pool.serving += 1;
                    drop(pool);
                    self.inner.pool_cv.notify_all();
                    return match self.open_reader() {
                        Ok(c) => Ok(Reader { conn: Some(c), inner: &self.inner }),
                        Err(e) => {
                            self.inner.pool.lock().unwrap_or_else(|p| p.into_inner()).open -= 1;
                            self.inner.pool_cv.notify_all();
                            Err(e)
                        }
                    };
                }
            }
            pool = self.inner.pool_cv.wait(pool).unwrap_or_else(|p| p.into_inner());
        }
    }

    fn open_reader(&self) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            &self.inner.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
        )?;
        unlock(&conn, &self.inner.path, self.inner.opts.key.as_ref())?;
        self.inner.kw.prepare_connection(&conn)?;
        configure(&conn, self.inner.opts.reader_cache_kib, self.inner.opts.mmap_bytes, self.inner.opts.key.is_some())?;
        conn.execute_batch("PRAGMA query_only = 1;")?;
        Ok(conn)
    }
}

/// Exclusive access to the write connection. See [`crate::write`].
pub struct Writer<'a> {
    pub(crate) conn: MutexGuard<'a, Connection>,
    pub(crate) inner: &'a Inner,
}

/// A pooled read connection. See [`crate::read`].
pub struct Reader<'a> {
    conn: Option<Connection>,
    pub(crate) inner: &'a Inner,
}

impl Deref for Reader<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn.as_ref().unwrap()
    }
}

impl DerefMut for Reader<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        self.conn.as_mut().unwrap()
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            // A connection left inside a transaction (a panic mid-read) is closed, not reused.
            let mut pool = self.inner.pool.lock().unwrap_or_else(|p| p.into_inner());
            if c.is_autocommit() {
                pool.idle.push(c);
            } else {
                pool.open -= 1;
            }
            drop(pool);
            self.inner.pool_cv.notify_all();
        }
    }
}

impl Reader<'_> {
    /// Runs `f` inside one read transaction, so every statement it issues sees
    /// the same snapshot even if the writer commits meanwhile.
    pub(crate) fn snapshot<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let c: &Connection = self;
        c.execute_batch("BEGIN")?;
        let r = f(c);
        let end = c.execute_batch(if r.is_ok() { "COMMIT" } else { "ROLLBACK" });
        let v = r?;
        end?;
        Ok(v)
    }
}
