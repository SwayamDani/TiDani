//! Storage in one DuckDB file: one transaction per source file, replace on
//! update, delete on remove, and a registry that maps every table back to
//! its file and sheet (each data row carries its source row in `_row`).
//!
//! Concurrency: DuckDB allows one read-write instance of a file, and a
//! read-only instance must not be open beside it in the same process. The
//! store therefore gates access: queries share a cached read-only instance
//! (external access off, memory and thread limits, configuration locked);
//! a write closes it, opens a read-write instance, commits, and closes that.
//! Queries wait while a file is being written; they never see a half-loaded
//! table or a lock error.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use duckdb::{params, AccessMode, Config, Connection};
use serde::{Deserialize, Serialize};

use secrets::{purpose, StoreKey};
use zeroize::Zeroizing;

use crate::error::{Error, KeyProblem, Result};
use crate::infer::InferOptions;
use crate::layout::{sql_name, LayoutOptions};
use crate::normalize::{plan, FilePlan};
use crate::read::{self, Format, ReadLimits};
use crate::registry::{status_of, Registry, SmallFile};
use crate::reread::{self, create_sql, Identity, MatCache, MatFile, ReplayPlan};

/// Format version of the registry; a different version means rebuild (RFC 0002 §2.4).
pub const FORMAT_VERSION: &str = "1";

/// Store settings.
#[derive(Debug, Clone)]
pub struct StoreOptions {
    /// Layout detection bounds.
    pub layout: LayoutOptions,
    /// Defaults for undecidable type questions.
    pub infer: InferOptions,
    /// Reader ceilings.
    pub read: ReadLimits,
    /// DuckDB memory limit while writing.
    pub writer_memory: String,
    /// DuckDB threads while writing.
    pub writer_threads: i64,
    /// DuckDB memory limit for queries.
    pub query_memory: String,
    /// DuckDB threads for queries.
    pub query_threads: i64,
    /// Distinct values kept per column for schema cards (cards may show fewer).
    pub dictionary_cap: usize,
    /// DuckDB block size for a newly created store file (a power of two from
    /// 16 KiB to 256 KiB). An existing file keeps the size it was made with.
    /// Small blocks cut the fixed cost of a small table; large ones compress a
    /// large table better. A block-size sweep chose 64 KiB: the smallest
    /// store for a large CSV, and much smaller than DuckDB's default 256 KiB
    /// on small files.
    pub block_size: u32,
    /// Which files are re-read at query time instead of copied, and the costs a query may cause.
    pub reread: RereadOptions,
    /// The node's master key. With one, the DuckDB file (its WAL and spill files
    /// included) and the registry are encrypted at rest under keys derived from
    /// it; without, both are plaintext. A store made one way cannot be opened the
    /// other way ([`crate::error::KeyProblem`]).
    pub key: Option<StoreKey>,
}

/// Small files are not copied into DuckDB: their decisions are saved and the
/// file is read again, verified, when a query names one of its tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RereadOptions {
    /// A sheet file (CSV, TSV, xlsx, xls, ods) of at most this many bytes...
    pub max_file_bytes: u64,
    /// ...and at most this many data rows over all its tables is re-read.
    pub max_rows: u64,
    /// Most re-read files one query may name.
    pub per_query_files: usize,
    /// Most source bytes one query may re-read (at least `max_file_bytes`).
    pub per_query_bytes: u64,
    /// Materialised files kept between queries.
    pub cache_files: usize,
    /// Ceiling on the estimated memory those hold.
    pub cache_bytes: usize,
}

impl Default for RereadOptions {
    fn default() -> Self {
        RereadOptions {
            max_file_bytes: 1 << 20,
            max_rows: 20_000,
            per_query_files: 8,
            per_query_bytes: 8 << 20,
            cache_files: 16,
            cache_bytes: 32 << 20,
        }
    }
}

impl RereadOptions {
    /// Every file is copied (nothing is re-read).
    pub fn never() -> RereadOptions {
        RereadOptions { max_file_bytes: 0, max_rows: 0, ..Default::default() }
    }
}

impl Default for StoreOptions {
    fn default() -> Self {
        StoreOptions {
            layout: LayoutOptions::default(),
            infer: InferOptions::default(),
            read: ReadLimits::default(),
            writer_memory: "512MB".into(),
            writer_threads: 2,
            query_memory: "256MB".into(),
            query_threads: 2,
            dictionary_cap: 50,
            block_size: 64 << 10,
            reread: RereadOptions::default(),
            key: None,
        }
    }
}

/// A file to ingest.
#[derive(Debug, Clone, Copy)]
pub struct SourceFile<'a> {
    /// The watch source it belongs to.
    pub source_id: i64,
    /// Path relative to the source root (what cards and results show).
    pub rel_path: &'a str,
    /// Where to read it.
    pub path: &'a Path,
    /// Clearance level score of the file (tables inherit it).
    pub level: i64,
}

/// Where a table's rows live (RFC 0002 decision 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    /// Rows copied into the store.
    Copied,
    /// Only the decisions are kept; the file is re-read, verified, at query time.
    Reread,
}

/// Summary statistics of a column, for schema cards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnStats {
    /// Non-null values.
    pub non_null: u64,
    /// Distinct non-null values.
    pub distinct: u64,
    /// Smallest value, as text (ordered types only).
    pub min: Option<String>,
    /// Largest value, as text.
    pub max: Option<String>,
    /// Every distinct value, sorted, when there are at most `dictionary_cap`.
    pub dictionary: Option<Vec<String>>,
    /// Character-class patterns of text values (`A-9999`), most frequent first.
    pub shapes: Vec<(String, u64)>,
    /// Shortest and longest text value, in characters.
    pub length: Option<(u64, u64)>,
}

/// A stored column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnInfo {
    /// SQL name.
    pub name: String,
    /// Header text as written.
    pub display: String,
    /// DuckDB type.
    pub sql_type: String,
    /// Unit from the header or the values.
    pub unit: Option<String>,
    /// 0-based sheet column, for normalised sheets.
    pub sheet_col: Option<u32>,
    /// Statistics.
    pub stats: ColumnStats,
}

/// A stored table and where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableInfo {
    /// Generated, quoted-safe table name.
    pub table: String,
    /// Watch source.
    pub source_id: i64,
    /// File path relative to the source.
    pub rel_path: String,
    /// Sheet name.
    pub sheet: String,
    /// 0-based sheet position.
    pub sheet_index: usize,
    /// 1-based table number within the sheet.
    pub table_index: usize,
    /// The sheet is hidden in the workbook.
    pub hidden: bool,
    /// Clearance level score.
    pub level: i64,
    /// Title rows above the table.
    pub title: Option<String>,
    /// Header row numbers.
    pub header_rows: Vec<u32>,
    /// First data row.
    pub first_row: u32,
    /// Last data row.
    pub last_row: u32,
    /// Stored rows.
    pub row_count: u64,
    /// Columns, without `_row`.
    pub columns: Vec<ColumnInfo>,
    /// Decisions that could change an answer.
    pub warnings: Vec<String>,
    /// Notes found below or beside the table.
    pub notes: Vec<String>,
    /// Facts about the file (encoding, delimiter).
    pub facts: Vec<String>,
    /// Where the rows live.
    pub placement: Placement,
}

/// What happened to a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    /// Tables stored.
    Indexed,
    /// Not a tabular file, or over a ceiling; nothing stored.
    Skipped(String),
    /// Reading or storing failed; nothing stored.
    Failed(String),
}

/// The ledger row of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    /// Watch source.
    pub source_id: i64,
    /// Relative path.
    pub rel_path: String,
    /// Stable tag inside table names.
    pub file_tag: String,
    /// Level score.
    pub level: i64,
    /// Bytes at ingest.
    pub size: u64,
    /// blake3 of the bytes at ingest.
    pub content_hash: String,
    /// Outcome.
    pub status: FileStatus,
    /// Tables stored.
    pub tables: Vec<String>,
}

/// Result of an ingest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestReport {
    /// Outcome.
    pub status: FileStatus,
    /// Tables stored (empty unless indexed).
    pub tables: Vec<String>,
    /// File-level warnings (reader); table warnings are on each table.
    pub warnings: Vec<String>,
}

/// The tabular store.
pub struct Store {
    path: PathBuf,
    opts: StoreOptions,
    gate: RwLock<()>,
    reader: Mutex<Option<Connection>>,
    registry: Registry,
    cache: Mutex<MatCache>,
}

/// A failed open without a key: an encrypted file is a missing key, anything else is DuckDB's own
/// error (no key was in the statement).
fn unkeyed_failure(e: duckdb::Error) -> Error {
    if e.to_string().to_lowercase().contains("encrypt") {
        Error::Key(KeyProblem::KeyRequired)
    } else {
        Error::Db(e)
    }
}

/// The catalog name of the store file on an instance that attaches it.
const STORED: &str = "stored";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Attach {
    Create,
    ReadWrite,
    ReadOnly,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS _tabular_meta (key VARCHAR, value VARCHAR);
CREATE TABLE IF NOT EXISTS _tabular_files (
    source_id BIGINT, rel_path VARCHAR, file_tag VARCHAR, level BIGINT, size BIGINT,
    content_hash VARCHAR, status VARCHAR, reason VARCHAR, warnings VARCHAR, ingested_at TIMESTAMP);
CREATE TABLE IF NOT EXISTS _tabular_tables (
    table_name VARCHAR, source_id BIGINT, rel_path VARCHAR, level BIGINT, info VARCHAR);
";

fn lock_err<T>(_: T) -> Error {
    Error::Meta("store lock poisoned".into())
}

/// Quote an identifier for DuckDB.
pub fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn quote_lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn file_hash(path: &Path) -> Result<(u64, String)> {
    let mut f = std::fs::File::open(path)?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 64 << 10];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        h.update(&buf[..n]);
    }
    Ok((size, h.finalize().to_hex().to_string()))
}

fn slug(rel_path: &str) -> String {
    let file = rel_path.rsplit(['/', '\\']).next().unwrap_or(rel_path);
    let mut s: String = sql_name(file).chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(24).collect();
    while s.ends_with('_') {
        s.pop();
    }
    if s.is_empty() {
        s = "file".into();
    }
    if s.starts_with(|c: char| c.is_ascii_digit()) {
        s.insert_str(0, "f_");
    }
    s
}

/// Shape of a text value: runs of upper-case letters `A`, lower-case `a`, each digit `9`, other characters as written.
pub fn text_shape(s: &str) -> String {
    let mut out = String::new();
    let mut last: Option<char> = None;
    for ch in s.chars().take(40) {
        let class = if ch.is_uppercase() {
            'A'
        } else if ch.is_alphabetic() {
            'a'
        } else if ch.is_ascii_digit() {
            '9'
        } else {
            ch
        };
        if (class == 'A' || class == 'a') && last == Some(class) {
            continue;
        }
        out.push(class);
        last = Some(class);
    }
    out
}

enum Kind {
    Sheets(Format),
    Parquet,
    Json,
}

fn kind_of(path: &Path) -> Option<Kind> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "parquet" => Some(Kind::Parquet),
        "json" | "jsonl" | "ndjson" => Some(Kind::Json),
        _ => Format::from_extension(&ext).map(Kind::Sheets),
    }
}

impl Store {
    /// Open the store at `path`, or prepare a new one. The DuckDB file itself
    /// is created by the first file large enough to be copied (see
    /// [`RereadOptions`]); the registry of everything else is the SQLite file
    /// beside it ([`Store::registry_path`]).
    pub fn open(path: impl AsRef<Path>, opts: StoreOptions) -> Result<Store> {
        let bs = opts.block_size;
        if !bs.is_power_of_two() || !(16 << 10..=256 << 10).contains(&bs) {
            return Err(Error::Meta(format!("block size {bs} is not a power of two from 16 KiB to 256 KiB")));
        }
        let r = &opts.reread;
        if r.per_query_bytes < r.max_file_bytes || r.per_query_files == 0 {
            return Err(Error::Meta(
                "reread: a query must be allowed at least one file of the largest re-read size".into(),
            ));
        }
        let path = path.as_ref().to_path_buf();
        let registry = Registry::open(&registry_path(&path), opts.key.as_ref())?;
        let cache = Mutex::new(MatCache::new(r.cache_files, r.cache_bytes));
        let store = Store { path, opts, gate: RwLock::new(()), reader: Mutex::new(None), registry, cache };
        if store.path.exists() {
            let conn = store.open_rw()?;
            store.init_schema(&conn)?;
            store.settle_placements(&conn)?;
        }
        Ok(store)
    }

    /// The DuckDB file (it exists only once a large table was stored).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The SQLite registry of re-read, skipped and failed files.
    pub fn registry_path(&self) -> PathBuf {
        registry_path(&self.path)
    }

    /// Options in use.
    pub fn options(&self) -> &StoreOptions {
        &self.opts
    }

    fn init_schema(&self, conn: &Connection) -> Result<()> {
        conn.execute_batch(SCHEMA)?;
        let version: Option<String> =
            conn.query_row("SELECT value FROM _tabular_meta WHERE key = 'format'", [], |r| r.get(0)).ok();
        match version {
            None => {
                conn.execute("INSERT INTO _tabular_meta VALUES ('format', ?)", params![FORMAT_VERSION])?;
            }
            Some(v) if v == FORMAT_VERSION => {}
            Some(v) => {
                return Err(Error::Meta(format!("store format {v}, this build reads {FORMAT_VERSION}: rebuild it")))
            }
        }
        Ok(())
    }

    /// A file held by both the DuckDB store and the registry can only be left by
    /// a crash between an ingest's two writes. Keep the copy that matches the
    /// file on disk (the registry's, if both do), drop the other.
    fn settle_placements(&self, conn: &Connection) -> Result<()> {
        for f in self.registry.files()? {
            let in_duck: i64 = conn.query_row(
                "SELECT count(*) FROM _tabular_files WHERE source_id = ? AND rel_path = ?",
                params![f.source_id, f.rel_path],
                |r| r.get(0),
            )?;
            if in_duck == 0 {
                continue;
            }
            let current = f.status == FileStatus::Indexed
                && reread::stat(Path::new(&f.path))
                    .ok()
                    .is_some_and(|(size, mtime)| size == f.identity.size && mtime == f.identity.mtime_ns);
            if current {
                conn.execute_batch("BEGIN TRANSACTION")?;
                drop_file_tables(conn, f.source_id, &f.rel_path)?;
                conn.execute_batch("COMMIT")?;
            } else {
                self.registry.remove(f.source_id, &f.rel_path)?;
            }
        }
        Ok(())
    }

    /// The `ATTACH` of the store file as [`STORED`], with the key when there is one. The
    /// statement holds the key: build it here, never log it, never put it in an error.
    fn attach_sql(&self, mode: Attach) -> Zeroizing<String> {
        let path = self.path.display().to_string().replace('\'', "''");
        let mut opts: Vec<String> = Vec::new();
        if mode == Attach::Create {
            opts.push(format!("BLOCK_SIZE {}", self.opts.block_size));
        }
        if mode == Attach::ReadOnly {
            opts.push("READ_ONLY".into());
        }
        let mut s = Zeroizing::new(format!("ATTACH '{path}' AS {STORED}"));
        if let Some(k) = &self.opts.key {
            opts.push(format!("ENCRYPTION_KEY '{}'", k.derive(purpose::TABULAR_DUCKDB).hex().as_str()));
        }
        if !opts.is_empty() {
            s.push_str(" (");
            s.push_str(&opts.join(", "));
            s.push(')');
        }
        s
    }

    /// Run an `ATTACH`. A failure is reported as a fixed message, because DuckDB may echo
    /// the statement, and the statement holds the key.
    fn attach(&self, conn: &Connection, mode: Attach) -> Result<()> {
        let sql = self.attach_sql(mode);
        match conn.execute_batch(&sql) {
            Ok(()) => Ok(()),
            Err(e) => Err(self.attach_failure(&e)),
        }
    }

    /// What an `ATTACH` failure means, without any of DuckDB's text (it may hold the key).
    fn attach_failure(&self, e: &duckdb::Error) -> Error {
        let m = Zeroizing::new(e.to_string().to_lowercase());
        if m.contains("encrypt") || m.contains("key") {
            if self.opts.key.is_none() {
                return Error::Key(KeyProblem::KeyRequired);
            }
            if m.contains("not encrypted") || m.contains("unencrypted") {
                return Error::Key(KeyProblem::NotEncrypted);
            }
            return Error::Key(KeyProblem::WrongKey);
        }
        Error::Meta("the store file could not be attached".into())
    }

    /// DuckDB writes an encrypted file only with OpenSSL, which comes with its `httpfs` extension: a
    /// download at run time that this build does not do (extension autoload is off, and the node
    /// must not fetch code). Without it, DuckDB refuses unless told that its bundled mbedtls
    /// (AES-GCM, as strong as OpenSSL's cipher) is acceptable. What it gives up is in its source:
    /// GCM nonces, the file's salt and key id come from a PCG generator seeded from the OS (64 bits
    /// per instance) rather than the OS generator directly, and mbedtls' AES is table-based, so not
    /// constant-time against a local cache-timing observer. The key itself, from this crate's HKDF
    /// over a key made by the OS generator, is untouched, and nonces are stored in the clear
    /// anyway, so what matters is only that they do not repeat. Reading needs none of this.
    fn allow_writes_without_openssl(&self, conn: &Connection) -> Result<()> {
        if self.opts.key.is_some() {
            conn.execute_batch("SET force_mbedtls_unsafe = 'true'")?;
        }
        Ok(())
    }

    /// Make [`STORED`] the default catalog of `conn` (a setting of the connection, not of the
    /// instance: every clone needs it).
    fn use_stored(conn: &Connection) -> Result<()> {
        conn.execute_batch(&format!("USE {STORED}"))?;
        Ok(())
    }

    /// Attach the store read-only to an in-memory instance that has re-read tables, and
    /// search both catalogs. For the per-query instance.
    pub(crate) fn attach_stored(&self, conn: &Connection) -> Result<()> {
        self.attach(conn, Attach::ReadOnly)?;
        conn.execute_batch(&format!("SET search_path = 'memory.main,{STORED}.main'"))?;
        Ok(())
    }

    fn base_config(&self) -> Result<Config> {
        Ok(Config::default().enable_autoload_extension(false)?.with("autoinstall_known_extensions", "false")?)
    }

    /// Create an empty database file with the configured block size. DuckDB
    /// takes the block size only at creation, through `ATTACH`, and records it
    /// in the file header, so later opens need no option.
    fn create_file(&self) -> Result<()> {
        let conn = Connection::open_in_memory_with_flags(self.base_config()?)?;
        self.allow_writes_without_openssl(&conn)?;
        self.attach(&conn, Attach::Create)?;
        conn.execute_batch(&format!("DETACH {STORED}"))?;
        Ok(())
    }

    fn open_rw(&self) -> Result<Connection> {
        let cfg = self
            .base_config()?
            .access_mode(AccessMode::ReadWrite)?
            .max_memory(&self.opts.writer_memory)?
            .threads(self.opts.writer_threads)?;
        if self.opts.key.is_none() {
            return Connection::open_with_flags(&self.path, cfg).map_err(unkeyed_failure);
        }
        let conn = Connection::open_in_memory_with_flags(cfg)?;
        self.allow_writes_without_openssl(&conn)?;
        self.attach(&conn, Attach::ReadWrite)?;
        Self::use_stored(&conn)?;
        // Spill files (DuckDB leaves them unencrypted by default) are encrypted, and go beside the store,
        // not into the working directory an in-memory instance would use.
        let tmp = format!("{}.tmp", self.path.display()).replace('\'', "''");
        conn.execute_batch(&format!("SET temp_file_encryption = true; SET temp_directory = '{tmp}'"))?;
        Ok(conn)
    }

    fn open_ro(&self) -> Result<Connection> {
        let cfg = Config::default()
            .max_memory(&self.opts.query_memory)?
            .threads(self.opts.query_threads)?
            .enable_autoload_extension(false)?
            .with("autoinstall_known_extensions", "false")?
            .with("allow_community_extensions", "false")?
            .with("max_temp_directory_size", "0B")?;
        if self.opts.key.is_none() {
            let cfg = cfg
                .access_mode(AccessMode::ReadOnly)?
                .enable_external_access(false)?
                .with("lock_configuration", "true")?;
            return Connection::open_with_flags(&self.path, cfg).map_err(unkeyed_failure);
        }
        // An in-memory instance cannot be opened read-only: the store file is attached READ_ONLY
        // instead (the instance's own catalog holds nothing). Attaching needs file access, so the
        // lock comes after.
        let conn = Connection::open_in_memory_with_flags(cfg)?;
        self.attach(&conn, Attach::ReadOnly)?;
        conn.execute_batch(
            "SET temp_file_encryption = true; SET enable_external_access = false; SET lock_configuration = true;",
        )?;
        Ok(conn)
    }

    /// Run `f` under the read gate, on a connection of the shared read-only
    /// instance when the DuckDB file exists.
    pub(crate) fn read_gate<T>(&self, f: impl FnOnce(Option<&Connection>) -> Result<T>) -> Result<T> {
        let _g = self.gate.read().map_err(lock_err)?;
        if !self.path.exists() {
            return f(None);
        }
        let conn = {
            let mut r = self.reader.lock().map_err(lock_err)?;
            if r.is_none() {
                *r = Some(self.open_ro()?);
            }
            match r.as_ref() {
                Some(c) => c.try_clone()?,
                None => return Err(Error::Meta("reader not open".into())),
            }
        };
        if self.opts.key.is_some() {
            Self::use_stored(&conn)?;
        }
        f(Some(&conn))
    }

    /// Run `f` on a connection of the shared read-only instance (the DuckDB file must exist).
    #[cfg(test)]
    pub(crate) fn with_reader<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.read_gate(|c| match c {
            Some(c) => f(c),
            None => Err(Error::Meta("no table is stored".into())),
        })
    }

    /// Run `f` under the write gate, with a read-write connection when the
    /// DuckDB file exists, or after creating it when `create` is set.
    fn write_gate<T>(&self, create: bool, f: impl FnOnce(Option<&Connection>) -> Result<T>) -> Result<T> {
        let _g = self.gate.write().map_err(lock_err)?;
        self.reader.lock().map_err(lock_err)?.take();
        if !self.path.exists() {
            if !create {
                return f(None);
            }
            self.create_file()?;
            let conn = self.open_rw()?;
            self.init_schema(&conn)?;
            let out = f(Some(&conn));
            drop(conn);
            return out;
        }
        let conn = self.open_rw()?;
        let out = f(Some(&conn));
        drop(conn);
        out
    }

    fn forget_cached(&self, source_id: i64, rel_path: &str) {
        if let Ok(mut c) = self.cache.lock() {
            c.forget(source_id, rel_path);
        }
    }

    /// Whether a file read by pass 1 is kept as decisions and re-read at query time.
    fn rereads(&self, size: u64, p: &FilePlan) -> bool {
        let rows: u64 = p.sheets.iter().flat_map(|s| s.layout.tables.iter()).map(|t| t.data_rows).sum();
        size <= self.opts.reread.max_file_bytes && rows <= self.opts.reread.max_rows
    }

    /// Ingest (or re-ingest) one file: its old tables are replaced in the same transaction.
    pub fn ingest(&self, file: &SourceFile<'_>) -> Result<IngestReport> {
        self.ingest_placed(file, false)
    }

    /// Like [`Store::ingest`], but the rows are always copied into the store, never kept as
    /// decisions to re-read from the file at query time: for a file that is deleted after its
    /// job (a Google Drive file's staged copy).
    pub fn ingest_copied(&self, file: &SourceFile<'_>) -> Result<IngestReport> {
        self.ingest_placed(file, true)
    }

    fn ingest_placed(&self, file: &SourceFile<'_>, force_copy: bool) -> Result<IngestReport> {
        // Stat before hashing: a write in between leaves a stat that no longer
        // matches, so the decisions are never reused for other bytes.
        let (_, mtime_ns) = reread::stat(file.path)?;
        let (size, hash) = file_hash(file.path)?;
        let identity = Identity { size, mtime_ns, hash };
        let kind = kind_of(file.path);
        // Pass 1 runs before taking the write gate: it only reads the file.
        let planned: std::result::Result<Option<FilePlan>, Error> = match &kind {
            Some(Kind::Sheets(fmt)) => read::open(file.path, *fmt, self.opts.read)
                .and_then(|mut src| plan(src.as_mut(), &self.opts.layout, &self.opts.infer).map(Some)),
            _ => Ok(None),
        };
        let small = match (&kind, &planned) {
            (Some(Kind::Sheets(fmt)), Ok(Some(p))) if !force_copy && self.rereads(size, p) => Some(*fmt),
            _ => None,
        };
        let json = match kind {
            Some(Kind::Json) if !force_copy && size <= self.opts.reread.max_file_bytes => {
                self.prepare_json(file, &identity).unwrap_or(None)
            }
            _ => None,
        };
        let copy = small.is_none() && json.is_none() && kind.is_some() && planned.is_ok();
        let report = self.write_gate(copy, |conn| {
            let tag = self.file_tag(conn, file)?;
            let outcome = match (&kind, planned) {
                (None, _) => Err(FileStatus::Skipped("not a tabular format".into())),
                (_, Err(Error::TooLarge(m))) => Err(FileStatus::Skipped(format!("too large: {m}"))),
                (_, Err(Error::Unsupported(m))) => Err(FileStatus::Skipped(m)),
                (_, Err(e)) => Err(FileStatus::Failed(e.to_string())),
                (Some(Kind::Json), _) if json.is_some() => match json {
                    Some(j) => {
                        self.keep_json(conn, file, &tag, j, &identity).map_err(|e| FileStatus::Failed(e.to_string()))
                    }
                    None => Err(FileStatus::Failed("internal: JSON plan lost".into())),
                },
                (Some(_), Ok(Some(p))) if small.is_some() => self
                    .keep_decisions(conn, file, &tag, small.unwrap_or(Format::Delimited), &p, &identity)
                    .map_err(|e| FileStatus::Failed(e.to_string())),
                (Some(k), Ok(p)) => match conn {
                    None => Err(FileStatus::Failed("store not open".into())),
                    Some(conn) => {
                        conn.execute_batch("BEGIN TRANSACTION")?;
                        match self.write_file(conn, file, &tag, k, p.as_ref(), size, &identity.hash) {
                            Ok(rep) => {
                                conn.execute_batch("COMMIT")?;
                                // The registry's row (an earlier small or failed version) goes after the commit.
                                self.registry.remove(file.source_id, file.rel_path)?;
                                Ok(rep)
                            }
                            Err(e) => {
                                let _ = conn.execute_batch("ROLLBACK");
                                Err(FileStatus::Failed(e.to_string()))
                            }
                        }
                    }
                },
            };
            match outcome {
                Ok(rep) => Ok(rep),
                Err(status) => {
                    // The old tables go too: what is kept must match the file on disk.
                    if let Some(conn) = conn {
                        conn.execute_batch("BEGIN TRANSACTION")?;
                        drop_file_tables(conn, file.source_id, file.rel_path)?;
                        conn.execute_batch("COMMIT")?;
                    }
                    let f = SmallFile {
                        source_id: file.source_id,
                        rel_path: file.rel_path.to_string(),
                        file_tag: tag,
                        level: file.level,
                        identity: identity.clone(),
                        status: status.clone(),
                        warnings: Vec::new(),
                        path: file.path.display().to_string(),
                        plan: None,
                    };
                    self.registry.replace(&f, &[])?;
                    Ok(IngestReport { status, tables: Vec::new(), warnings: Vec::new() })
                }
            }
        });
        self.forget_cached(file.source_id, file.rel_path);
        report
    }

    /// A small file: its decisions, cards and identity go to the registry; its
    /// rows are read once here (for the cards' statistics) and not kept.
    fn keep_decisions(
        &self,
        conn: Option<&Connection>,
        file: &SourceFile<'_>,
        tag: &str,
        fmt: Format,
        p: &FilePlan,
        identity: &Identity,
    ) -> Result<IngestReport> {
        let base = format!("{}_{}", slug(file.rel_path), tag);
        let rp = ReplayPlan::from_plan(p, |s, t| format!("{base}_s{}t{t}", s + 1));
        let mut src = read::open(file.path, fmt, self.opts.read)?;
        let mat = MatFile::read(file.source_id, file.rel_path, identity.clone(), &rp, src.as_mut())?;
        let mem = self.scratch()?;
        mat.load(&mem)?;
        let mut infos = table_infos(file, p, &rp, Placement::Reread);
        for info in &mut infos {
            fill_stats(&mem, info, self.opts.dictionary_cap)?;
        }
        drop(mem);
        self.save_small(conn, file, tag, rp, infos, p.notes.warnings.clone(), identity)
    }

    /// A small JSON file is re-read only when this crate's reading of it gives
    /// exactly the table DuckDB's `read_json` gives (scalar columns, the same
    /// rows in the same order after casting to DuckDB's inferred types).
    /// Otherwise it is copied as before. Runs before the write gate.
    fn prepare_json(&self, file: &SourceFile<'_>, identity: &Identity) -> Result<Option<JsonReady>> {
        let bytes = std::fs::read(file.path)?;
        if blake3::hash(&bytes).to_hex().as_str() != identity.hash {
            return Ok(None);
        }
        let mem = self.scratch()?;
        let path = quote_lit(&file.path.to_string_lossy());
        mem.execute_batch(&format!("CREATE TABLE _dk AS SELECT * FROM read_json({path})"))?;
        let cols = json_columns(&describe(&mem, "_dk")?, false);
        if cols.is_empty() || cols.iter().any(|(_, _, ty)| !scalar_type(ty)) {
            return Ok(None);
        }
        let rows: i64 = mem.query_row("SELECT count(*) FROM _dk", [], |r| r.get(0))?;
        if rows as u64 > self.opts.reread.max_rows {
            return Ok(None);
        }
        let rp = ReplayPlan::for_json("_rr".into(), &cols);
        let ident = Identity { size: bytes.len() as u64, ..identity.clone() };
        let mat = match MatFile::read_json(file.source_id, file.rel_path, ident, &rp, &bytes) {
            Ok(m) => m,
            Err(_) => return Ok(None),
        };
        if mat.load(&mem).is_err() {
            return Ok(None);
        }
        let mut select = vec!["CAST(row_number() OVER () AS INTEGER) AS _row".to_string()];
        select.extend(cols.iter().map(|(orig, n, _)| format!("{} AS {}", quote_ident(orig), quote_ident(n))));
        let diff: i64 = mem.query_row(
            &format!(
                "WITH d AS (SELECT {} FROM _dk) SELECT (SELECT count(*) FROM (SELECT * FROM d EXCEPT ALL SELECT * FROM _rr)) + (SELECT count(*) FROM (SELECT * FROM _rr EXCEPT ALL SELECT * FROM d))",
                select.join(", ")
            ),
            [],
            |r| r.get(0),
        )?;
        if diff != 0 {
            return Ok(None);
        }
        mem.execute_batch("DROP TABLE _dk")?;
        Ok(Some(JsonReady { mem, cols }))
    }

    fn keep_json(
        &self,
        conn: Option<&Connection>,
        file: &SourceFile<'_>,
        tag: &str,
        j: JsonReady,
        identity: &Identity,
    ) -> Result<IngestReport> {
        let name = format!("{}_{}_s1t1", slug(file.rel_path), tag);
        j.mem.execute_batch(&format!("ALTER TABLE _rr RENAME TO {}", quote_ident(&name)))?;
        let mut info = TableInfo {
            table: name.clone(),
            source_id: file.source_id,
            rel_path: file.rel_path.to_string(),
            sheet: Path::new(file.rel_path).file_stem().and_then(|s| s.to_str()).unwrap_or("data").to_string(),
            sheet_index: 0,
            table_index: 1,
            hidden: false,
            level: file.level,
            title: None,
            header_rows: Vec::new(),
            first_row: 1,
            last_row: 0,
            row_count: 0,
            columns: j
                .cols
                .iter()
                .map(|(orig, n, ty)| ColumnInfo {
                    name: n.clone(),
                    display: orig.clone(),
                    sql_type: ty.clone(),
                    unit: None,
                    sheet_col: None,
                    stats: ColumnStats::default(),
                })
                .collect(),
            warnings: Vec::new(),
            notes: Vec::new(),
            facts: vec!["json; types as DuckDB infers them".into()],
            placement: Placement::Reread,
        };
        fill_stats(&j.mem, &mut info, self.opts.dictionary_cap)?;
        let rp = ReplayPlan::for_json(name, &j.cols);
        self.save_small(conn, file, tag, rp, vec![info], Vec::new(), identity)
    }

    #[allow(clippy::too_many_arguments)]
    fn save_small(
        &self,
        conn: Option<&Connection>,
        file: &SourceFile<'_>,
        tag: &str,
        rp: ReplayPlan,
        infos: Vec<TableInfo>,
        warnings: Vec<String>,
        identity: &Identity,
    ) -> Result<IngestReport> {
        let f = SmallFile {
            source_id: file.source_id,
            rel_path: file.rel_path.to_string(),
            file_tag: tag.to_string(),
            level: file.level,
            identity: identity.clone(),
            status: FileStatus::Indexed,
            warnings: warnings.clone(),
            path: file.path.display().to_string(),
            plan: Some(rp),
        };
        self.registry.replace(&f, &infos)?;
        // A copy from when the file was large goes after the registry holds the new version.
        if let Some(conn) = conn {
            conn.execute_batch("BEGIN TRANSACTION")?;
            drop_file_tables(conn, file.source_id, file.rel_path)?;
            conn.execute_batch("COMMIT")?;
        }
        Ok(IngestReport { status: FileStatus::Indexed, tables: infos.into_iter().map(|t| t.table).collect(), warnings })
    }

    /// A writable in-memory DuckDB instance under the query limits, for
    /// statistics at ingest and, locked down, for queries over re-read tables.
    pub(crate) fn scratch(&self) -> Result<Connection> {
        let cfg = Config::default()
            .access_mode(AccessMode::ReadWrite)?
            .max_memory(&self.opts.query_memory)?
            .threads(self.opts.query_threads)?
            .enable_autoload_extension(false)?
            .with("autoinstall_known_extensions", "false")?
            .with("allow_community_extensions", "false")?
            .with("max_temp_directory_size", "0B")?;
        let conn = Connection::open_in_memory_with_flags(cfg)?;
        if self.opts.key.is_some() {
            // Nothing spills (the size cap is zero); if that ever changed, it would be encrypted.
            conn.execute_batch("SET temp_file_encryption = true")?;
        }
        Ok(conn)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_file(
        &self,
        conn: &Connection,
        file: &SourceFile<'_>,
        tag: &str,
        kind: &Kind,
        planned: Option<&FilePlan>,
        size: u64,
        hash: &str,
    ) -> Result<IngestReport> {
        drop_file_tables(conn, file.source_id, file.rel_path)?;
        let base = format!("{}_{}", slug(file.rel_path), tag);
        let mut infos = Vec::new();
        let mut file_warnings = Vec::new();
        match (kind, planned) {
            (Kind::Sheets(fmt), Some(p)) => {
                file_warnings = p.notes.warnings.clone();
                // The same replay of saved decisions as a re-read file's, so a
                // table holds the same rows whichever way it is kept.
                let rp = ReplayPlan::from_plan(p, |s, t| format!("{base}_s{}t{t}", s + 1));
                for t in rp.tables() {
                    conn.execute_batch(&create_sql(t))?;
                }
                let mut apps = Vec::new();
                for t in rp.tables() {
                    apps.push(conn.appender(&t.name)?);
                }
                let mut src = read::open(file.path, *fmt, self.opts.read)?;
                rp.replay(src.as_mut(), &mut |ti, row| {
                    apps[ti].append_row(duckdb::appender_params_from_iter(row.iter()))?;
                    Ok(())
                })?;
                for mut a in apps {
                    a.flush()?;
                }
                infos = table_infos(file, p, &rp, Placement::Copied);
            }
            (Kind::Parquet, _) | (Kind::Json, _) => {
                let name = format!("{base}_s1t1");
                let path = file.path.to_string_lossy();
                let (scan, rownum) = match kind {
                    Kind::Parquet => (format!("read_parquet({}, file_row_number = true)", quote_lit(&path)), true),
                    _ => (format!("read_json({})", quote_lit(&path)), false),
                };
                conn.execute_batch(&format!("CREATE TEMP TABLE _stage AS SELECT * FROM {scan}"))?;
                let cols = describe(conn, "_stage")?;
                let mut select = vec![if rownum {
                    "CAST(file_row_number + 1 AS INTEGER) AS _row".to_string()
                } else {
                    "CAST(row_number() OVER () AS INTEGER) AS _row".to_string()
                }];
                let mut columns = Vec::new();
                for (orig, n, ty) in json_columns(&cols, rownum) {
                    select.push(format!("{} AS {}", quote_ident(&orig), quote_ident(&n)));
                    columns.push(ColumnInfo {
                        name: n,
                        display: orig,
                        sql_type: ty,
                        unit: None,
                        sheet_col: None,
                        stats: ColumnStats::default(),
                    });
                }
                conn.execute_batch(&format!(
                    "CREATE TABLE {} AS SELECT {} FROM _stage; DROP TABLE _stage;",
                    quote_ident(&name),
                    select.join(", ")
                ))?;
                infos.push(TableInfo {
                    table: name,
                    source_id: file.source_id,
                    rel_path: file.rel_path.to_string(),
                    sheet: Path::new(file.rel_path).file_stem().and_then(|s| s.to_str()).unwrap_or("data").to_string(),
                    sheet_index: 0,
                    table_index: 1,
                    hidden: false,
                    level: file.level,
                    title: None,
                    header_rows: Vec::new(),
                    first_row: 1,
                    last_row: 0,
                    row_count: 0,
                    columns,
                    warnings: Vec::new(),
                    notes: Vec::new(),
                    facts: vec![format!("read by DuckDB ({})", if rownum { "parquet" } else { "json" })],
                    placement: Placement::Copied,
                });
            }
            (Kind::Sheets(_), None) => return Err(Error::Meta("no plan".into())),
        }
        for info in &mut infos {
            fill_stats(conn, info, self.opts.dictionary_cap)?;
            let json = serde_json::to_string(info).map_err(|e| Error::Meta(e.to_string()))?;
            conn.execute(
                "INSERT INTO _tabular_tables VALUES (?, ?, ?, ?, ?)",
                params![info.table, file.source_id, file.rel_path, file.level, json],
            )?;
        }
        let tables: Vec<String> = infos.iter().map(|t| t.table.clone()).collect();
        insert_file_row(conn, file, tag, size, hash, &FileStatus::Indexed, &file_warnings)?;
        Ok(IngestReport { status: FileStatus::Indexed, tables, warnings: file_warnings })
    }

    /// Remove a file and its tables. Returns whether it was known.
    pub fn remove(&self, source_id: i64, rel_path: &str) -> Result<bool> {
        let out = self.write_gate(false, |conn| {
            let mut known = false;
            if let Some(conn) = conn {
                conn.execute_batch("BEGIN TRANSACTION")?;
                let n = drop_file_tables(conn, source_id, rel_path)?;
                let k = conn.execute(
                    "DELETE FROM _tabular_files WHERE source_id = ? AND rel_path = ?",
                    params![source_id, rel_path],
                )?;
                conn.execute_batch("COMMIT")?;
                known = n > 0 || k > 0;
            }
            Ok(self.registry.remove(source_id, rel_path)? || known)
        });
        self.forget_cached(source_id, rel_path);
        out
    }

    /// Change a file's level (classification changed); its tables follow.
    pub fn set_level(&self, source_id: i64, rel_path: &str, level: i64) -> Result<bool> {
        self.write_gate(false, |conn| {
            let mut known = false;
            if let Some(conn) = conn {
                conn.execute_batch("BEGIN TRANSACTION")?;
                let k = conn.execute(
                    "UPDATE _tabular_files SET level = ? WHERE source_id = ? AND rel_path = ?",
                    params![level, source_id, rel_path],
                )?;
                let infos = load_infos(conn, "WHERE source_id = ? AND rel_path = ?", params![source_id, rel_path])?;
                for mut info in infos {
                    info.level = level;
                    let json = serde_json::to_string(&info).map_err(|e| Error::Meta(e.to_string()))?;
                    conn.execute(
                        "UPDATE _tabular_tables SET level = ?, info = ? WHERE table_name = ?",
                        params![level, json, info.table],
                    )?;
                }
                conn.execute_batch("COMMIT")?;
                known = k > 0;
            }
            Ok(self.registry.set_level(source_id, rel_path, level)? || known)
        })
    }

    /// Every file the store knows, with its outcome.
    pub fn files(&self) -> Result<Vec<FileRecord>> {
        let mut out = self.read_gate(|conn| {
            let mut out = Vec::new();
            if let Some(conn) = conn {
                let mut st = conn.prepare(
                    "SELECT source_id, rel_path, file_tag, level, size, content_hash, status, reason FROM _tabular_files ORDER BY source_id, rel_path",
                )?;
                let rows = st.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, Option<String>>(7)?,
                    ))
                })?;
                for row in rows {
                    let (source_id, rel_path, file_tag, level, size, content_hash, status, reason) = row?;
                    let tables = load_infos(conn, "WHERE source_id = ? AND rel_path = ?", params![source_id, rel_path])?
                        .into_iter()
                        .map(|t| t.table)
                        .collect();
                    out.push(FileRecord {
                        source_id,
                        rel_path,
                        file_tag,
                        level,
                        size: size as u64,
                        content_hash,
                        status: status_of(&status, reason),
                        tables,
                    });
                }
            }
            for f in self.registry.files()? {
                let tables = self.registry.table_names(f.source_id, &f.rel_path)?;
                out.push(FileRecord {
                    source_id: f.source_id,
                    rel_path: f.rel_path,
                    file_tag: f.file_tag,
                    level: f.level,
                    size: f.identity.size,
                    content_hash: f.identity.hash,
                    status: f.status,
                    tables,
                });
            }
            Ok(out)
        })?;
        out.sort_by(|a, b| (a.source_id, &a.rel_path).cmp(&(b.source_id, &b.rel_path)));
        Ok(out)
    }

    /// Stored and re-read tables at or below `max_level` (and named `name`), sorted by name.
    pub(crate) fn infos_on(
        &self,
        conn: Option<&Connection>,
        max_level: i64,
        name: Option<&str>,
    ) -> Result<Vec<TableInfo>> {
        let mut out = match (conn, name) {
            (None, _) => Vec::new(),
            (Some(c), None) => load_infos(c, "WHERE level <= ?", params![max_level])?,
            (Some(c), Some(n)) => load_infos(c, "WHERE table_name = ? AND level <= ?", params![n, max_level])?,
        };
        out.extend(self.registry.infos(max_level, name)?);
        out.sort_by(|a, b| a.table.cmp(&b.table));
        Ok(out)
    }

    /// Tables at or below `max_level`, sorted by name.
    pub fn tables(&self, max_level: i64) -> Result<Vec<TableInfo>> {
        self.read_gate(|conn| self.infos_on(conn, max_level, None))
    }

    /// One table, if it exists at or below `max_level`.
    pub fn table(&self, name: &str, max_level: i64) -> Result<Option<TableInfo>> {
        self.read_gate(|conn| Ok(self.infos_on(conn, max_level, Some(name))?.into_iter().next()))
    }

    /// The saved state of a re-read file (identity, decisions, where it is read from).
    pub(crate) fn small_file(&self, source_id: i64, rel_path: &str) -> Result<Option<SmallFile>> {
        self.registry.file(source_id, rel_path)
    }

    /// The materialised-file cache.
    pub(crate) fn cache(&self) -> &Mutex<MatCache> {
        &self.cache
    }

    /// Files held in the materialised-file cache, and their estimated bytes.
    pub fn cache_stats(&self) -> (usize, usize) {
        self.cache.lock().map(|c| (c.len(), c.bytes())).unwrap_or((0, 0))
    }

    /// Bytes on disk: the DuckDB file and its write-ahead log, and the registry
    /// and its journal.
    pub fn size_bytes(&self) -> u64 {
        let reg = self.registry_path();
        [
            self.path.clone(),
            PathBuf::from(format!("{}.wal", self.path.display())),
            reg.clone(),
            PathBuf::from(format!("{}-journal", reg.display())),
        ]
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum()
    }

    /// Fold DuckDB's write-ahead log into the file, so `size_bytes` reflects
    /// compressed storage. Nothing to do while no table is stored.
    pub fn checkpoint(&self) -> Result<()> {
        self.write_gate(false, |conn| match conn {
            Some(c) => Ok(c.execute_batch("CHECKPOINT")?),
            None => Ok(()),
        })
    }

    /// The file's tag: kept from an earlier ingest, else the shortest blake3
    /// prefix no other file of either registry holds.
    fn file_tag(&self, conn: Option<&Connection>, file: &SourceFile<'_>) -> Result<String> {
        if let Some(t) = self.registry.tag_of(file.source_id, file.rel_path)? {
            return Ok(t);
        }
        if let Some(conn) = conn {
            if let Ok(t) = conn.query_row(
                "SELECT file_tag FROM _tabular_files WHERE source_id = ? AND rel_path = ?",
                params![file.source_id, file.rel_path],
                |r| r.get::<_, String>(0),
            ) {
                return Ok(t);
            }
        }
        let mut h = blake3::Hasher::new();
        h.update(&file.source_id.to_le_bytes());
        h.update(file.rel_path.as_bytes());
        let hex = h.finalize().to_hex().to_string();
        let mut len = 8;
        loop {
            let tag = &hex[..len];
            let in_duck = match conn {
                Some(c) => {
                    c.query_row("SELECT count(*) FROM _tabular_files WHERE file_tag = ?", params![tag], |r| {
                        r.get::<_, i64>(0)
                    })? > 0
                }
                None => false,
            };
            if !in_duck && !self.registry.tag_used(tag)? {
                return Ok(tag.to_string());
            }
            len += 2;
            if len > hex.len() {
                return Err(Error::Meta("no free file tag".into()));
            }
        }
    }
}

/// Columns DuckDB read from a Parquet or JSON file: (name in the file, SQL name, type).
fn json_columns(cols: &[(String, String)], rownum: bool) -> Vec<(String, String, String)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (orig, ty) in cols {
        if rownum && orig == "file_row_number" {
            continue;
        }
        let mut n = sql_name(orig);
        if n.is_empty() {
            n = "column".into();
        }
        let mut k = 1;
        let base_n = n.clone();
        while !seen.insert(n.clone()) {
            k += 1;
            n = format!("{base_n}_{k}");
        }
        out.push((orig.clone(), n, ty.clone()));
    }
    out
}

/// A small JSON file checked by `prepare_json`: its table (as `_rr`) on an in-memory instance.
struct JsonReady {
    mem: Connection,
    cols: Vec<(String, String, String)>,
}

fn registry_path(duck: &Path) -> PathBuf {
    duck.with_extension("registry.sqlite")
}

/// Infos of a sheet file's tables, in the replay plan's order.
fn table_infos(file: &SourceFile<'_>, p: &FilePlan, rp: &ReplayPlan, placement: Placement) -> Vec<TableInfo> {
    let mut names = rp.tables().map(|t| t.name.clone());
    let mut infos = Vec::new();
    for sheet in &p.sheets {
        for (i, t) in sheet.layout.tables.iter().enumerate() {
            let Some(name) = names.next() else { return infos };
            let mut warnings = p.notes.warnings.clone();
            warnings.extend(sheet.layout.warnings.iter().cloned());
            warnings.extend(t.warnings.iter().cloned());
            let mut notes = sheet.layout.notes.clone();
            notes.extend(t.notes.iter().cloned());
            let columns = t
                .columns
                .iter()
                .zip(&t.decisions)
                .map(|(c, d)| ColumnInfo {
                    name: c.name.clone(),
                    display: c.display.clone(),
                    sql_type: d.ty.sql().to_string(),
                    unit: c.unit.clone().or_else(|| d.unit.clone()),
                    sheet_col: Some(c.col),
                    stats: ColumnStats::default(),
                })
                .collect();
            infos.push(TableInfo {
                table: name,
                source_id: file.source_id,
                rel_path: file.rel_path.to_string(),
                sheet: sheet.info.name.clone(),
                sheet_index: sheet.info.index,
                table_index: i + 1,
                hidden: sheet.info.hidden,
                level: file.level,
                title: t.title.clone(),
                header_rows: t.header_rows.clone(),
                first_row: t.first_row,
                last_row: t.last_row,
                row_count: 0,
                columns,
                warnings,
                notes,
                facts: p.notes.facts.clone(),
                placement,
            });
        }
    }
    infos
}

fn describe(conn: &Connection, table: &str) -> Result<Vec<(String, String)>> {
    let mut st = conn.prepare(&format!("DESCRIBE {}", quote_ident(table)))?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

fn drop_file_tables(conn: &Connection, source_id: i64, rel_path: &str) -> Result<usize> {
    let names: Vec<String> = {
        let mut st = conn.prepare("SELECT table_name FROM _tabular_tables WHERE source_id = ? AND rel_path = ?")?;
        let rows = st.query_map(params![source_id, rel_path], |r| r.get::<_, String>(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    for n in &names {
        conn.execute_batch(&format!("DROP TABLE IF EXISTS {}", quote_ident(n)))?;
    }
    conn.execute("DELETE FROM _tabular_tables WHERE source_id = ? AND rel_path = ?", params![source_id, rel_path])?;
    conn.execute("DELETE FROM _tabular_files WHERE source_id = ? AND rel_path = ?", params![source_id, rel_path])?;
    Ok(names.len())
}

fn insert_file_row(
    conn: &Connection,
    file: &SourceFile<'_>,
    tag: &str,
    size: u64,
    hash: &str,
    status: &FileStatus,
    warnings: &[String],
) -> Result<()> {
    let (s, reason) = match status {
        FileStatus::Indexed => ("indexed", None),
        FileStatus::Skipped(r) => ("skipped", Some(r.clone())),
        FileStatus::Failed(r) => ("failed", Some(r.clone())),
    };
    let w = serde_json::to_string(warnings).map_err(|e| Error::Meta(e.to_string()))?;
    conn.execute(
        "INSERT INTO _tabular_files VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, current_timestamp)",
        params![file.source_id, file.rel_path, tag, file.level, size as i64, hash, s, reason, w],
    )?;
    Ok(())
}

fn load_infos(conn: &Connection, filter: &str, p: impl duckdb::Params) -> Result<Vec<TableInfo>> {
    let mut st = conn.prepare(&format!("SELECT info FROM _tabular_tables {filter} ORDER BY table_name"))?;
    let rows = st.query_map(p, |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for j in rows {
        out.push(serde_json::from_str(&j?).map_err(|e| Error::Meta(e.to_string()))?);
    }
    Ok(out)
}

fn scalar_type(t: &str) -> bool {
    !(t.contains('[') || t.contains("STRUCT") || t.contains("MAP") || t.contains("UNION") || t == "JSON")
}

fn fill_stats(conn: &Connection, info: &mut TableInfo, dict_cap: usize) -> Result<()> {
    let q = quote_ident(&info.table);
    let (rows, first, last): (i64, Option<i32>, Option<i32>) =
        conn.query_row(&format!("SELECT count(*), min(_row), max(_row) FROM {q}"), [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    info.row_count = rows as u64;
    if info.last_row == 0 {
        info.first_row = first.unwrap_or(0) as u32;
        info.last_row = last.unwrap_or(0) as u32;
    }
    for col in &mut info.columns {
        let c = quote_ident(&col.name);
        let scalar = scalar_type(&col.sql_type);
        let sql = if scalar {
            format!(
                "SELECT count({c}), count(DISTINCT {c}), CAST(min({c}) AS VARCHAR), CAST(max({c}) AS VARCHAR) FROM {q}"
            )
        } else {
            format!("SELECT count({c}), 0, NULL, NULL FROM {q}")
        };
        let (nn, distinct, min, max): (i64, i64, Option<String>, Option<String>) =
            conn.query_row(&sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        let mut stats = ColumnStats { non_null: nn as u64, distinct: distinct as u64, ..Default::default() };
        let text = col.sql_type == "VARCHAR";
        let ordered = scalar && !text && col.sql_type != "BOOLEAN";
        if ordered {
            stats.min = min;
            stats.max = max;
        }
        if scalar && distinct > 0 && (distinct as usize) <= dict_cap {
            let mut st = conn.prepare(&format!(
                "SELECT DISTINCT CAST({c} AS VARCHAR) AS v FROM {q} WHERE {c} IS NOT NULL ORDER BY v LIMIT {}",
                dict_cap + 1
            ))?;
            let vals = st.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
            stats.dictionary = Some(vals);
        }
        if text && nn > 0 {
            let (lmin, lmax): (i64, i64) =
                conn.query_row(&format!("SELECT min(length({c})), max(length({c})) FROM {q}"), [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
            stats.length = Some((lmin as u64, lmax as u64));
            let mut st =
                conn.prepare(&format!("SELECT {c} FROM {q} WHERE {c} IS NOT NULL ORDER BY _row LIMIT 1000"))?;
            let vals = st.query_map([], |r| r.get::<_, String>(0))?;
            let mut counts: BTreeMap<String, u64> = BTreeMap::new();
            for v in vals {
                *counts.entry(text_shape(&v?)).or_default() += 1;
            }
            let mut shapes: Vec<(String, u64)> = counts.into_iter().collect();
            shapes.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            shapes.truncate(5);
            stats.shapes = shapes;
        }
        col.stats = stats;
    }
    Ok(())
}

/// Column types that are numbers, for callers that care.
pub fn is_numeric_type(t: &str) -> bool {
    matches!(t, "BIGINT" | "INTEGER" | "DOUBLE" | "FLOAT" | "SMALLINT" | "TINYINT" | "HUGEINT" | "UBIGINT" | "UINTEGER")
        || t.starts_with("DECIMAL")
}
