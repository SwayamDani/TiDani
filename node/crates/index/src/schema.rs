//! Tables of `index.db` (RFC 0002 §3.1) and the `meta` record.
//!
//! Everything is integers inside: a path is stored once in `files`, a chunk
//! refers to its file and to its text by integer id, and the keyword index is
//! keyed by text id. The keyword engine's own tables are created by the
//! [`KeywordIndex`](crate::keyword::KeywordIndex) implementation.

use crate::error::{Error, Result};
use rusqlite::{params, Connection, OptionalExtension};

/// Bumped on any change to the tables below or to what their columns mean.
/// An index with another version is rebuilt, never migrated.
pub const FORMAT_VERSION: i64 = 4;

// Column notes (kept out of the DDL: SQLite stores a statement's text, comments inside it included,
// in `sqlite_schema`, which costs pages in every index):
// files: content_hash is BLAKE3 of the file's bytes (32 bytes); converter is converters.converter_id;
//   status is ledger::Status; indexed_at is unix seconds; doc_text is doc_text.doc_id when the text is stored.
// texts: text_id is the keyword index rowid; hash the keyed 64-bit hash of the text; refs the chunks pointing
//   here; len the term occurrences (BM25); slot the vector slot.
// chunks: chunk_id is never reused; start/end are byte offsets into the file's text.
// doc_text: hash is BLAKE3 of the converted text.
pub(crate) const DDL: &str = r#"
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value ANY
) WITHOUT ROWID;

-- Source roots. A file's path is stored relative to its root, once.
-- Few rows; uniqueness of `root` is kept by Tx::source (an index for it would cost a page).
CREATE TABLE sources (
    source_id INTEGER PRIMARY KEY,
    root      TEXT NOT NULL
);

-- Converter name and version, once each: a file row stores the integer.
CREATE TABLE converters (
    converter_id INTEGER PRIMARY KEY,
    name         TEXT NOT NULL,
    version      TEXT NOT NULL
);

-- The ledger (§5.3): one row per discovered file, whatever its outcome.
CREATE TABLE files (
    file_id           INTEGER PRIMARY KEY,
    source_id         INTEGER NOT NULL,
    rel_path          TEXT NOT NULL,
    size              INTEGER NOT NULL,
    mtime_ns          INTEGER NOT NULL,
    content_hash      BLOB,
    converter         INTEGER,
    status            INTEGER NOT NULL,
    reason            TEXT,
    level             INTEGER NOT NULL DEFAULT 0,
    indexed_at        INTEGER,
    doc_text          INTEGER,
    UNIQUE (source_id, rel_path)
);
-- Moves are found by the first 8 bytes of the hash (the full hash is then compared): the index
-- holds 8 bytes per file instead of 32. No index on `status`: counts and status pages scan the ledger.
CREATE INDEX files_hash ON files (substr(content_hash, 1, 8));

-- One row per distinct chunk text (§3.5 content addressing): one set of
-- postings and one vector slot however many files contain it.
CREATE TABLE texts (
    text_id INTEGER PRIMARY KEY AUTOINCREMENT,
    hash    INTEGER NOT NULL UNIQUE,
    refs    INTEGER NOT NULL,
    len     INTEGER NOT NULL,
    slot    INTEGER NOT NULL
);

CREATE TABLE chunks (
    chunk_id  INTEGER PRIMARY KEY AUTOINCREMENT,
    file_id   INTEGER NOT NULL,
    ordinal   INTEGER NOT NULL,
    start     INTEGER NOT NULL,
    end       INTEGER NOT NULL,
    unit_kind INTEGER NOT NULL DEFAULT 0,
    unit_ref  TEXT,
    level     INTEGER NOT NULL,
    band      INTEGER NOT NULL,
    text_id   INTEGER NOT NULL
);
CREATE INDEX chunks_file ON chunks (file_id, ordinal);
CREATE INDEX chunks_text ON chunks (text_id, level, band);

-- Converted text of documents that are not plain UTF-8 files (§3.4), zstd,
-- shared by files with identical converted text.
CREATE TABLE doc_text (
    doc_id INTEGER PRIMARY KEY,
    hash   BLOB NOT NULL UNIQUE,
    refs   INTEGER NOT NULL,
    zstd   BLOB NOT NULL
);

-- Vector slots released by deleted texts, reused lowest first.
CREATE TABLE free_slots (slot INTEGER PRIMARY KEY);

-- Files promoted to the 4-bit hot tier: when, when last hit by a query, and how many texts were coded.
CREATE TABLE hot (
    file_id     INTEGER PRIMARY KEY,
    promoted_at INTEGER NOT NULL,
    hit_at      INTEGER NOT NULL,
    slots       INTEGER NOT NULL
);

-- Per-band document frequency of term hashes for the routing Bloom filter
-- (§9.3). A projection: see term_band.rs for why it is refreshed from the
-- keyword index rather than counted in each file's transaction.
CREATE TABLE term_band (
    term_hash INTEGER NOT NULL,
    band      INTEGER NOT NULL,
    df        INTEGER NOT NULL,
    PRIMARY KEY (term_hash, band)
) WITHOUT ROWID;

-- Running centroid sums per (band, cluster) (§9.2): see vectors/cluster.rs.
CREATE TABLE clusters (
    band       INTEGER NOT NULL,
    cluster_id INTEGER NOT NULL,
    n          INTEGER NOT NULL,
    sum        BLOB NOT NULL,
    PRIMARY KEY (band, cluster_id)
) WITHOUT ROWID;

-- Per-band cluster centers, one i8 per dimension. A chunk's cluster is a
-- function of its stored sign code and this table; a band without rows has
-- the single cluster 0. Changed only by `Index::recluster`.
CREATE TABLE codebook (
    band       INTEGER NOT NULL,
    cluster_id INTEGER NOT NULL,
    center     BLOB NOT NULL,
    PRIMARY KEY (band, cluster_id)
) WITHOUT ROWID;
"#;

/// Keys of the `meta` table.
pub mod key {
    pub const FORMAT_VERSION: &str = "format_version";
    pub const TOKENIZER_VERSION: &str = "tokenizer_version";
    pub const KEYWORD_BACKEND: &str = "keyword_backend";
    pub const TEXT_HASH_KEY: &str = "text_hash_key";
    pub const MODEL_ID: &str = "model_id";
    pub const MODEL_REV: &str = "model_rev";
    pub const DIM: &str = "dim";
    pub const QUANTISATION: &str = "quantisation";
    pub const NEXT_SLOT: &str = "next_slot";
    /// Number of texts in the keyword index and the sum of their lengths
    /// (BM25 needs N and the average length), kept in each transaction.
    pub const LEX_DOCS: &str = "lex_docs";
    pub const LEX_LEN: &str = "lex_len";
    /// Chunks added or removed since `term_band` was last refreshed.
    pub const BAND_CHANGES: &str = "band_changes";
    pub const BAND_REFRESHED_AT: &str = "band_refreshed_at";
    /// Chunks added plus removed, and chunks removed, since the routing
    /// filters were last rebuilt (the builder subtracts what it saw).
    pub const FILTER_CHANGES: &str = "filter_changes";
    pub const FILTER_REMOVED: &str = "filter_removed";
    /// `clustered_n_<band>`: chunks of the band when it was last reclustered.
    pub fn clustered_n(band: u8) -> String {
        format!("clustered_n_{band}")
    }
}

pub(crate) fn get_meta<T: rusqlite::types::FromSql>(conn: &Connection, k: &str) -> Result<Option<T>> {
    Ok(conn.query_row("SELECT value FROM meta WHERE key = ?1", [k], |r| r.get(0)).optional()?)
}

pub(crate) fn set_meta<T: rusqlite::ToSql>(conn: &Connection, k: &str, v: T) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![k, v],
    )?;
    Ok(())
}

pub(crate) fn add_meta(conn: &Connection, k: &str, delta: i64) -> Result<()> {
    if delta != 0 {
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = value + excluded.value",
            params![k, delta],
        )?;
    }
    Ok(())
}

/// Checks that a stored meta value equals what this build expects.
pub(crate) fn expect_meta(conn: &Connection, path: &str, k: &'static str, expected: &str) -> Result<()> {
    let found: Option<rusqlite::types::Value> = get_meta(conn, k)?;
    let found = match found {
        Some(rusqlite::types::Value::Integer(i)) => i.to_string(),
        Some(rusqlite::types::Value::Text(s)) => s,
        Some(other) => format!("{other:?}"),
        None => "missing".into(),
    };
    if found != expected {
        return Err(Error::Incompatible { path: path.into(), what: k, found, expected: expected.into() });
    }
    Ok(())
}
