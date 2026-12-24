# index

The node's index store (RFC 0002 §3, phase 1): one SQLite database holding
the ledger of files, the chunks, the keyword index, the stored text of
converted documents and the routing tables. Every change to a file is one
transaction.

## Data model

```text
sources    (source_id, root)                               a source root, stored once
files      (file_id, source_id, rel_path, size, mtime_ns,  the ledger: one row per discovered file,
            content_hash, converter, status, reason,       status indexed / skipped / failed / stale
            level, indexed_at, doc_text)                   with a reason
converters (converter_id, name, version)                   each converter name + version once
texts      (text_id, hash, refs, len, slot)                one row per distinct chunk text (§3.5):
                                                           keyed 64-bit hash, reference count, length
                                                           in terms (BM25), vector slot (phase 2)
chunks     (chunk_id, file_id, ordinal, start, end,        byte range in the file's text, structural
            unit_kind, unit_ref, level, band, text_id)     unit, clearance level and band
doc_text   (doc_id, hash, refs, zstd)                      converted text of non-plain files (§3.4)
lexical    FTS5, contentless, detail=none, rowid=text_id   the keyword index (behind a trait)
free_slots (slot)                                          vector slots released, reused lowest first
term_band  (term_hash, band, df)                           routing projection, see below
clusters   (band, cluster_id, n, sum)                      per-cluster sign-bit counts (vectors, see below)
codebook   (band, cluster_id, center)                      per-band cluster centers, i8 per dimension
meta       (key, value)                                    format and tokenizer version, keyword backend,
                                                           text-hash key, model identity, BM25 totals,
                                                           next slot, changes since the band refresh
```

Integers inside, strings at the edge: a path appears once, in `files`.
Identical chunk texts (duplicate files, unchanged paragraphs) share one
`texts` row, one set of postings and one vector slot; each chunk keeps its
own level, and a search returns a text through the oldest chunk the caller
may see. Chunk and text ids are never reused.

Offsets are byte offsets into the file's text: the file's own bytes for
plain UTF-8 files (`store_text: false`), the stored converted text otherwise.
A file that is not valid UTF-8 must be indexed with `store_text: true`.

The crate never tokenises on its own. Terms come from a [`Tokenizer`]
(text in, normalised terms out); its version is stored in `meta` and an index
built under another version, format or keyword backend is refused with
`Error::Incompatible`, so the caller rebuilds beside it and swaps.
`SimpleTokenizer` is a stand-in for tests and the bench binary (lower-casing,
identifier splitting into whole + parts, CJK bigrams).

## The transaction rule

Every write to a file (`index_file`, `record_outcome`, `delete_file`,
`rename_file`, `mark_stale`) is one SQLite transaction that changes the ledger
row, the chunks, the text reference counts, the postings, the vector slot
allocator and the BM25 totals together. Replacing content inserts the new
chunks first and then drops the old ones, so unchanged paragraphs keep their
text, postings and slot. A crash leaves the old state or the new one
(tested by aborting inside a transaction and by SIGKILL during writes).
`Writer::transaction` groups several files in one commit for bulk ingest;
each file is still all-or-nothing.

Tokenising and hashing happen in `Index::prepare`, outside the writer lock.

Reads: `Reader::read_chunk` refuses to serve text unless the file's size and
mtime equal the ledger's and the text read hashes to the indexed text
(`ReadOutcome::Stale` otherwise; the caller marks the file stale and
reconciliation reports it changed). Converted documents are read from the
stored text after the same stat check.

Concurrency: WAL mode, one writer behind a mutex, a FIFO pool of read
connections each working on one snapshot per query. Readers never wait for
the writer's transactions. Passive checkpoints cannot reset a WAL that some
reader is always using, so after a commit that leaves the WAL above 32 MiB
(at most once a second) the writer holds new reads in the pool, waits up to
250 ms for running ones, truncates the WAL and releases them.

Settling: the connection sets `wal_autocheckpoint = 1000` pages and
`journal_size_limit = 16 MiB`. Passive checkpoints copy pages into the
database but never shrink the `-wal` file, so after a bulk ingest the WAL
stays at up to 16 MiB, below the 32 MiB truncation threshold, until something
truncates it. In `tests/settle.rs` a WAL is present before `Writer::settle`
and empty after. `Writer::settle` does the same
pause, bounded wait and `wal_checkpoint(TRUNCATE)` as above, whatever the WAL
size, and returns `Ok(false)` if readers kept the log from being truncated
(the data is safe; the caller retries later). The aligner calls it when its
queue goes idle and at shutdown.

## term_band

The RFC asks for per-band term counts updated in each file's transaction.
Decrementing them on delete needs the deleted chunk's terms, which a
contentless index without positions cannot list and the changed file no
longer has. Keeping them (a forward index plus a term dictionary) would cost
more than the keyword index itself. So the
exact counts are derived from the keyword index, which is transactional:
`Reader::band_df(term)` answers from the current snapshot,
`Reader::scan_band_terms` streams every discriminative term's per-band counts
for building a Bloom filter, and `Index::refresh_term_band` materialises them
into `term_band` in batches. `meta.band_changes` counts chunk changes since
the last refresh.

## Tests

```sh
cd node/crates/index
cargo test                                   # unit, lifecycle, crash, concurrency
INDEX_TEST_KEY=1 cargo test                  # the same suites on a keyed (encrypted) index
```

`cargo build --release --features bench` builds `index-bench` (it pulls in
Tantivy), the corpus and timing tool behind the design choices below;
`index-bench --key` turns encryption on.

## Vectors (phase 2, RFC §3.3)

Enabled by `Options::vectors = Some(VectorConfig { model_id, model_rev,
dim, int8 })`. Four memory-mapped files beside `index.db`, addressed by
`texts.slot` (a slot belongs to a distinct text, not a chunk):

| File | Per slot | Holds |
|---|---|---|
| `{db}-vectors.b1` | dim/8 (48 B) | sign-bit code |
| `{db}-vectors.i8` | tier dims (128 B) | int8 tier, only with `int8: Some(..)` |
| `{db}-vectors.i4` | dim/2 (192 B at 384) | hot tier (§3.9), only with `hot: Some(..)`; one rotated 4-bit code per text, filled only for files that queries hit (table `hot`); an all-zero record means none |
| `{db}-vectors.own` | 8 B | the `text_id` the record was written for |
| `{db}-vectors.lvl` | 4 B | lowest level of the text's chunks (0 = free); header has the clean flag; `flock`ed |

**Model identity.** Model id, revision, dimension and quantisation
(`b1` or `b1+i8p{dims}s{seed}`) go into `meta` when the index is created
and are checked at every open: any difference, or opening a vector index
without vectors (or the reverse once texts exist), is `Error::Incompatible`.
The files carry a fingerprint of the same identity.

**Consistency with the SQLite transaction** (details in `src/vectors/mod.rs`):

1. A new text's records are written into a slot that is free in the
   committed state, and `msync`ed before `COMMIT`. A crash before the
   commit leaves bytes in a free slot; a commit on disk implies its records.
2. Slots freed in a transaction join `free_slots` only at its end, so a
   batch never overwrites a record that is still live in the committed
   state.
3. Levels are written to `.lvl` after the commit. The clean flag is set only
   by an orderly close after syncing everything; any other exit rebuilds the
   level array from SQLite at the next open and checks every live text's
   owner record. A mismatch is `Error::VectorStore`, never a served vector.
4. The scan reads (score, slot, owner) under the files' read lock; each hit
   must have its owner text in the reader's snapshot *at that slot* and a
   chunk at or below the caller's level. Text ids are never reused, so a
   score is only ever reported for the text whose vector produced it, and
   the level filter is exact whatever the mask held.

Tested: failpoints that abort after the records are written, after their
sync, and after `COMMIT` before the levels are applied; SIGKILL during
batched writes; in-process rollback; readers during writes; damaged and
half-created files. Two deliberate mutations (no rebuild on unclean open;
freeing slots inside the transaction) each fail the crash tests.

**Writer API.** `Index::chunks_needing_vectors(&prepared)` lists the
chunks whose text is new; `Index::attach_vector(&mut prepared, chunk,
&[f32])` (or `encode_vector` + `PreparedFile::set_codes` with pre-quantised
`VectorCodes`) supplies them; `index_file` fails with
`Error::MissingVector { chunk }` if a new text has none. The crate has no
embedding dependency.

**Search.** `Reader::vector_search(query, max_level, k, rescore)`:
an exact scan of every slot whose level is at or below `max_level`, the
float query scored against the sign bits through per-byte tables of `i16`
partial sums (24 KiB per query at 384 dims; integer sums), a bounded top-k
heap, no allocation per slot, eligible slots listed per 256-slot block
without branching. `rescore = N > 0` rescores the best N with the int8 tier.
Returns `VectorHit { chunk_id, text_id, score }` (cosine against the sign
vector, or in the int8 tier). Portable Rust only: no intrinsics, so there is
no separate SIMD path to keep in step with a scalar one.

**Routing sums and the codebook (§9.2).** Each band has up to a few
clusters. `codebook (band, cluster_id, center)` holds one i8 per dimension
per cluster; there is no per-chunk column. A chunk's cluster is
`assign(code, centers)`: the center with the highest score, the score being
`sum_j center[j] * (+1 if bit j of the sign code is set else -1)` (ties to
the lowest id; no codebook rows = cluster 0). `clusters (band, cluster_id,
n, sum)` holds, per cluster, the chunk count and per dimension how many
chunks have the sign bit set, updated in each file's transaction.

*Exactness.* The cluster is a pure function of the stored code and the
band's codebook, so a delete subtracts from the cluster the insert added to
as long as the codebook did not change in between. The codebook changes only
in `Index::recluster(band, k, seed)`, which replaces the band's rows and
recomputes the band's sums from scratch (assigning every chunk, duplicates of
a shared text counted per chunk) in one write transaction, so no delta
crosses a codebook change. Training (spherical k-means on the ±1 vectors,
k-means++ start from a seeded splitmix, at most 25 iterations, at most 20,000
codes by stride, centers quantised to i8, assignment by the same integer
`assign`, empty clusters re-seeded from the worst-fitting code) reads a
snapshot outside the writer; the swap re-reads the band's codes from the
committed state. `k <= 1` or fewer than `2k` chunks removes the codebook.
`meta.clustered_n_<band>` records the band's chunk count at the last
recluster, for a policy to compare. The API: `Reader::band_sums()` (ordered
by band, cluster), `BandSums::centroid()` / `BandSums::merge()` (band total),
`Reader::codebook(band)`, `Reader::clustered_n(band)`,
`Reader::chunk_codes(f)` (every chunk with band, level and code, one
snapshot, for offline recomputation), `Reader::band_levels()` (min and max
level and count per band). `FORMAT_VERSION` is 2: an index of version 1 is
rebuilt, as for any version change.

*Term and name scans for Bloom filters* (nothing stored per term):
`Reader::scan_band_term_strings(max_df, select, f(term, band, df))` (as
`scan_band_terms`, which hands the hash), and
`Reader::file_names_by_band(f(rel_path, band))`, a file's name belonging to
the lowest band of its chunks only. `meta.filter_changes` (chunks added plus
removed) and `meta.filter_removed` (chunks removed) count since the filters
were built: `Reader::filter_counters()`, `Index::consume_filter_counters`
(subtracts what a builder saw at its start, keeping changes made during the
build), `Reader::chunk_total()`. `PreparedFile::chunk_terms()` lists each
prepared chunk's band, level and distinct terms (the index's own: folded
tokenizer output, `valid_term`-filtered) for incremental filter updates.
What is **not** done: split and merge of clusters, and sums of float vectors
(not kept, so not exactly reversible).

**Not done.** Vector files never shrink (freed slots are reused, but there
is no slot compaction); the model change protocol of §6.3 (build beside,
swap) is not implemented, a mismatch is just an error; one `Index` per
database, readers in other processes are not supported; the int8 tier only
supports the seeded projection (no shipped matrix).

### Vector design notes

- **Asymmetric scoring.** The float query against the sign bits ranks
  clearly better than Hamming distance between bit codes, at the same
  48 bytes per slot.
- **No 128-dimension int8 tier by default.** A seeded random projection to
  128 dimensions ranks worse than the bits it rescores, and the projection
  itself is the loss. Full-dimension rescoring (int8 or 4-bit at 384
  dimensions) recovers float32's ranking, which is why the hot tier (§3.9) is
  a rotated 4-bit code at full dimension.
- **Growth.** The vector files grow by a quarter of their capacity, at least
  256 slots a step, so a small index does not carry a large sparse file. The
  owner and level arrays cost 12 B per slot.
- **Scan choices.** `i16` partial-sum tables were faster than `f32` ones, and
  the per-block branchless compaction of eligible slots was kept over a
  per-slot branch because it bounds the worst case (scattered masks, which
  slot reuse produces).
- **Write cost.** The vector `msync` per transaction is small next to
  embedding the same file.

## Keyword index design

### Ranking without positions

FTS5's `bm25()` returns 0.0 for every row under `detail=none` (and
`detail=column`): it reads term frequency from positions, so there is no
ranking at all, not even binary BM25. The crate ranks itself (BM25, k1 1.2,
b 0.75, MaxScore over FTS5 row-id lists, lengths from `texts.len`), with
term frequency taken as 1. Restoring term frequency would need positions
(`detail=full`) or "tf bucket" tokens (`t\u1` when tf >= 2, `t\u2` >= 4,
`t\u3` >= 8, scored as tf rounded down to a power of two); both cost more
keyword-index space than the budget allows, so neither is shipped.

Indexing single CJK characters alongside bigrams was not adopted: it grows
CJK text's index for little gain. CJK text is above the keyword budget
either way, because bigrams make the dictionary large.

### Pruning very common terms (E1)

The keyword index does not store 61 English function words (`keyword/stop.rs`:
"the", "of", "is" ...). Their idf is below 0.7, so they barely rank anything;
document length still counts them. Queries drop them too (a query made only
of them finds nothing in the keyword lane; the dense lane still answers).
`keyword_backend` is now `fts5-none-2`, so older indexes are refused and
rebuilt. Pruning shrinks the keyword index without hurting ranking.

Tried and rejected: FTS5 `columnsize=0` would drop `lexical_docsize` but
SQLite refuses it together with `contentless_delete=1`.

### Fixed cost per file (E2)

A short file's cost is mostly the keyword postings, the `files` ledger row
and its indexes, its chunk and its text. Changes (format version 3, so older
indexes are rebuilt): `files_status` dropped (ledger counts scan the
ledger; nothing paged by status in production); `files_hash` indexes only the first 8 bytes of the hash
(the full hash is compared after); converter name and version interned in `converters`; the unique index
on `sources.root` dropped (`Tx::source` already looks up before insert); comments inside the DDL moved out
(SQLite stores them in `sqlite_schema`). An empty index is mostly one 4 KiB
root page per table and index, so fewer objects is the only lever.

Tried and not adopted: `page_size = 2048` shrinks the empty index but gives
no gain at scale and adds B-tree and cipher-page overhead when keyed, so the
4096 default stays. Not done: truncating `content_hash` to 16 bytes and a
path-prefix table would each need a format decision; left for review.

### Why FTS5 and not Tantivy

A Tantivy prototype (term frequencies, no positions) queries faster and
ranks with real tf, but its index is larger than the keyword budget, it
needs a commit and a reader reload per file (or batching, which breaks
per-file atomicity), and it is a second store with no shared commit: a crash
between the two commits leaves them disagreeing, and repairing needs the
source files re-read, since the index keeps no text. FTS5 meets the budget
and keeps one transaction per file. If ranking quality turns out to need tf,
the cheaper move is tf-bucket tokens in FTS5, which needs the budget raised.

### Writes, deletes and memory

- A query right after a single-file update is slower than a steady one,
  because each commit invalidates the readers' page cache; there is no stall.
- Deleted space is reused at once; `compact` and `vacuum` return it to the
  file system.
- Memory is bounded by configuration: the SQLite page caches have a fixed
  24 MiB cap.

When to compact: after deletions, `compact(Step { pages: 256 })` between
files under the governor until the keyword index stops shrinking; `vacuum()`
only after mass deletion (it rewrites the file).

## At rest

`Options::key` takes the node's master key (`secrets::StoreKey`); `None` keeps the index in plaintext. The
index derives its own keys from it. **Threat model:** this protects files at rest from another OS user, a
stolen disk, backups and sync tools; it does not protect against malware running as the same user while the
node is unlocked (the key is in the node's memory then, and so is the decrypted data).

Design:

- **`index.db` and its WAL: SQLCipher** (AES-256, per page, HMAC), built from the vendored SQLCipher with
  OpenSSL's libcrypto compiled in (CommonCrypto on macOS). Every connection (the writer and each pooled
  reader) runs `PRAGMA key = "x'<hex>'"` as its first statement with the raw key
  `master.derive(purpose::INDEX_DB)` (no PBKDF2: it is already 256 random bits), then reads `sqlite_master`
  to verify it. The keyword index (FTS5, custom tokenizer), WAL mode and incremental vacuum work as before.
  A keyed index uses `temp_store = MEMORY`: SQLCipher does not reliably encrypt temporary files. SQLCipher
  disables mmap of the database file (`mmap_bytes` is 0 by default anyway).
- **Vector files: `.b1` (sign codes) and `.i8` (int8 tier) are encrypted** with AES-256-CTR, which keeps
  their length and slot layout. Each file's header holds 16 random bytes of salt (bytes 24..40) and a flag
  (byte 40, 1 = encrypted), written when the file is created (also after a reset). File key =
  `master.derive_with(purpose::VECTORS, salt)`. The counter block of block `j` of the record written for
  text `text_id` is `text_id` (i64 LE) || `j` (u64 LE). Text ids are AUTOINCREMENT and a new database or
  reset file gets a new salt. Records are encrypted before they reach the mapped pages.
- **Decrypting accessors only.** The mapped regions and the raw slot readers are private to
  `vectors/files.rs`; the rest of the crate reads codes through `VectorFiles::{bits_of, int8_of,
  int8_cosine_at, scan}`. Code that reads `.b1`/`.i8` bytes directly (a future clustering pass) fails to
  compile instead of getting ciphertext.
- **The scan** decrypts only the slots that pass the level mask, one 256-slot block at a time with one
  batched AES call per block, using each slot's owner (from `.own`) for the counter. With no key the scan
  is the unchanged `quant::scan` over the mapped bytes.
- **Errors.** An encrypted index opened without a key, a plaintext one opened with a key, or a wrong key
  fails with `Error::Incompatible { what: "encryption", .. }` (never containing the key); the caller
  rebuilds the index, as for any other incompatibility. SQLCipher also logs `hmac check failed` to stderr
  on a wrong key.

What stays plaintext: the `.own` file (text ids) and `.lvl` file (level codes), which are not
content-derived; file sizes, the number of slots, and the vector file headers (magic, record size, model
fingerprint, salt). SQLite page counts and the WAL's length are visible. Process memory is not protected.

Counter reuse is closed by reserving text ids outside SQLite's transaction: a keyed index takes each new
text's id from a counter that is not rolled back (`max(next_id, the id SQLite would pick)`), so a
rolled-back or crashed transaction burns its ids and no id encrypts two records. `reserved_upto`, a u64 in
the `.b1` header (bytes 41..49), is raised by 4096 and synced before any record in the new block is written;
at open the counter starts at `max(reserved_upto, sqlite_sequence + 1)`. Encrypted vector files of the
earlier format (flag byte 1, no reservation) are refused with the typed error. Unkeyed indexes keep
SQLite's own ids. The keystream XOR works in 8-byte words.

### Cost of encryption

The keyed vector scan pays AES over the eligible slots, so it is slower than
the plaintext scan; keyword reads cost about the same keyed or not, and
writes cost somewhat more per transaction. `index.db` grows slightly keyed;
the vector files keep their size.
