# tabular

The node's tabular vertical (RFC 0002 §8.2, phase 5). Spreadsheets and
delimited files are normalised into tables in one DuckDB file. The crate
produces schema cards for the cloud model, and it validates and runs
read-only SQL written elsewhere. The node never writes SQL from a question and
never runs a model. RFC decision 4 (the cloud model writes SQL against schema
cards) is still unconfirmed. Everything here is needed either way, except the
validated-SQL path, which only that decision uses.

```rust
use tabular::{card::CardOptions, sql::QueryOptions, store::*};
let store = Store::open("tabular.duckdb", StoreOptions::default())?;
let report = store.ingest(&SourceFile { source_id: 1, rel_path: "messy/totals_row.csv", path: &abs, level: 0 })?;
let cards = store.schema_cards(&["totals_row_csv_1a2b3c4d_s1t1"], caller_level, &CardOptions::default())?;
println!("{}", cards[0].render());
let result = store.query("SELECT department FROM totals_row_csv_1a2b3c4d_s1t1 ORDER BY cost DESC LIMIT 1",
                         &QueryOptions { max_level: caller_level, ..Default::default() })?;
// result.rows, result.total_rows, result.truncated, result.tables[i].{rel_path, sheet, warnings}
```

## Public API

| Item | What it does |
|---|---|
| `store::Store::open(path, StoreOptions)` | Opens or creates the store. A store with a different `FORMAT_VERSION` is refused, so it must be rebuilt (RFC §2.4). |
| `Store::ingest(&SourceFile)` | Ingests a new file or replaces an old one, in one transaction. Returns `IngestReport { status: Indexed / Skipped(reason) / Failed(reason), tables, warnings }`. A failed or skipped file loses its old tables and is recorded with the reason. |
| `Store::remove(source_id, rel_path)` | Deletes a file's tables and its ledger row. |
| `Store::set_level(source_id, rel_path, level)` | Applies a classification change. The file's tables follow it. |
| `Store::files()` | Lists every file with its outcome, blake3 hash, size and tables. The caller (ingest) uses it to skip unchanged files. |
| `Store::tables(max_level)`, `Store::table(name, max_level)` | Return `TableInfo`: provenance (file, sheet, header rows, data row range), columns with types, units and statistics, warnings, notes and reader facts. |
| `Store::schema_cards(names, max_level, &CardOptions)`, `Store::file_cards(..)` | Build the bounded cards (see below). `SchemaCard::render()` gives the compact text and serde gives JSON. |
| `Store::query(sql, &QueryOptions)` | Validates and executes. Returns `QueryResult { columns, rows, total_rows, truncated, sql_executed, tables }` or `QueryError::{Rejected, Timeout, Failed}`. |
| `sql::validate(sql, readable)` | The validator on its own, with no database. |
| `read::*`, `layout::*`, `infer::*`, `lex::*` | Readers, layout detection, type decisions and cell lexing. They are public so the `ingest` crate can reuse them. |

## Storage

Everything lives in one DuckDB file (the `duckdb` crate, bundled, with its
parquet and json extensions compiled in).

- **Tables.** Each table found in a file is a DuckDB table named
  `{file slug}_{file tag}_s{sheet}t{table}`, for example
  `blank_row_csv_3f2a9c1b_s1t1`. The file tag is the first 8 hex digits of
  blake3(source id, relative path). On first ingest it is checked against the
  ledger and lengthened until no other file holds it, then stored and reused on
  every re-ingest. Two files therefore never collide (`blank_row.csv` and
  `blank_row.xlsx` used to), and a file keeps its names across updates.
- **Provenance.** Every table has a first column, `_row INTEGER`, holding the
  1-based row of the sheet (for delimited files, the line the record starts on;
  for JSON, the array position as DuckDB reads it; for Parquet, the file row).
  `_tabular_tables` maps each table to its file, sheet, header rows, title,
  columns, statistics and warnings. `_tabular_files` is the per-file ledger.
- **Transactions.** An ingest runs `BEGIN`, drops the file's old tables and
  registry rows, creates and fills the new ones, then commits. Queries never see
  a half-loaded file. If anything fails, the transaction rolls back and the file
  is recorded as failed (its old tables are removed in a second transaction, so
  what is stored never claims to be the current file).
- **Concurrency.** A DuckDB file allows one read-write instance per process, and
  a read-only instance must not be open beside it. `Store` gates access with a
  lock:
  - Queries share a cached read-only instance.
  - A write closes it, opens a read-write instance, commits and closes.
  - Pass 1 of an ingest (reading and layout) runs before taking the lock.
    Pass 2 (converting and appending) runs inside it.
  - So queries wait during pass 2 of a file.
- **Where rows live.** Small files are not copied (`Placement::Reread`, next
  section); large ones are (`Placement::Copied`). Querying large xlsx and
  Parquet files in place (decision 7) is not built. The planned design:
  - Above a threshold, store only the card and statistics, as computed now.
  - At query time, load the sheet into a temporary table on the query
    connection, before the configuration is locked, using the same readers and
    router.
  - For Parquet, which DuckDB can scan in place, the query connection would need
    external access for that one path. That conflicts with turning external
    access off globally, so loading through the crate's own reader is the
    likely route. Not built.

### Block size

The store is created with 64 KiB DuckDB blocks (`StoreOptions::block_size`;
DuckDB's default is 256 KiB). A block size can only be chosen when the file is
created, so `Store::open` creates a new file through `ATTACH ... (BLOCK_SIZE
n)`. 64 KiB was chosen from a sweep of block sizes: it keeps a large CSV
within the RFC's 0.25 budget for text formats (DuckDB picks dictionary+FSST
for strings, bit-packing for integers and dates, and ALP for decimals), so
no other lever (dictionary encoding by hand, sorted layout) was needed.

**Small files miss the budget at every block size**: a table costs a few
blocks of fixed overhead whatever its size. Smaller blocks help small files
and hurt large ones; one store has one block size. The fix is the next
section: small files are not copied.

### Small files are re-read at query time

A sheet file (CSV, TSV, xlsx, xls, ods) of at most
`RereadOptions::max_file_bytes` (1 MiB) and `max_rows` (20,000 data rows over
its tables), and a JSON file under the same bounds that passes the check
below, is not copied into DuckDB (`Placement::Reread`). The store keeps,
in a SQLite file beside the DuckDB file (`tabular.registry.sqlite`, rollback
journal, no WAL):

- the schema cards' `TableInfo` (columns, types, statistics, warnings, notes),
  computed at ingest from one read of the file;
- the decisions needed to rebuild the rows without pass 1 (`reread::ReplayPlan`):
  per sheet its column groups and merged cells, per table its data-row range,
  the rows inside it that are not data (totals, repeated headers, notes), and
  per column its sheet column, name, type and conversion (decimal separator,
  date order); for JSON, each column's key and the type DuckDB's `read_json`
  inferred;
- the file's identity: size, mtime (ns) and blake3, and where it was read from.

The DuckDB file is created only when the first file too large for this is
stored, so a node whose spreadsheets are all small has no DuckDB file at all.
Copied files go through the same replay of the same plan (`write_file`), so a
table holds the same rows whichever way it is kept.

**At query time** (`Store::query`, `sql/exec.rs`):

1. The readable set is the stored and the re-read tables at or below the
   caller's level, and the one validator (`validate`) runs over it, before
   anything is read. An unreadable re-read table is refused with exactly the
   message of a missing one, as a stored one is.
2. Only if the validated statement names a re-read table: at most
   `per_query_files` (8) such files and `per_query_bytes` (8 MiB) of them,
   else the statement is refused.
3. Each file is checked against its identity. Its size and mtime must match;
   then from the cache, or else the file is read once into memory, its blake3
   must match, and that same snapshot of bytes is replayed with the saved
   decisions (`read::open_bytes`), so the rows come from exactly the bytes
   that were verified. A file that does not match (or is gone) is not
   answered: `QueryError::Stale` lists the files, and the aligner's handler
   queues them for re-indexing, as the retrieve crate does for stale text, and
   answers `sql_error` with `error_kind: stale` (the cloud does not repair it).
4. The tables named are loaded into a new in-memory DuckDB instance (query
   memory and thread limits, no extension autoload, no spilling). If stored
   tables are named too, the DuckDB file is attached `READ_ONLY` and put on
   the search path, so unqualified names reach both and joins work.
5. The instance is locked down (`enable_external_access = false`,
   `lock_configuration = true`), then the statement goes through the same
   path as on the stored instance (`query_on`: LIMIT rewrite, DuckDB's own
   parse checked again, watchdog, row and byte caps). The result's `tables`
   carry file, sheet and warnings as for a stored table.
6. The instance is dropped after the query.

The materialised files are kept in an LRU (`cache_files` 16, `cache_bytes`
32 MiB of estimated memory); a cache hit still checks size and mtime, not the
hash.

**Why the boundary holds the same way.** The validator, the DuckDB re-check
and the caps are the same functions with the same readable set; nothing is
loaded until the statement has passed validation, and only tables the caller
may read are loaded. The engine layer differs in one respect: the per-query
instance is in-memory and writable, so SQL that skipped validation could
write to the tables loaded for that one query, which nobody else sees and
which are dropped with the instance. It cannot read or write files, change
settings, install, load or attach anything, or write to the attached store
(`the_per_query_instance_is_locked_down` runs those statements directly on
it). `SET search_path` is a session setting that the configuration lock does
not cover; it only reorders lookup between the two catalogs, and no `SET`
passes validation. Tests: the clearance and adversarial tests in
`tests/store.rs` run with both tables re-read, both stored, and each mixed
way (secret re-read and open stored, and the reverse), every adversarial
case included; `tests/reread.rs` covers the stale file (same size and mtime,
other bytes: caught by the hash), joins across placements, moving a file
between placements, the caps and the cache.

**JSON.** A small JSON file is re-read only when its records are an array of
objects, one object, or one object per line, every column DuckDB infers is
scalar, and the crate's own reading (values as text, cast to DuckDB's types)
gives exactly the table `read_json` gives (`EXCEPT ALL` both ways, checked at
ingest). Otherwise it is copied as before. Parquet is always copied.

**Choosing the threshold.** A copied table costs at least three 64 KiB
blocks, so it reaches the plain-text bound only for files of a few MB; the
registry costs a page or less per file (cards and plans are zstd-compressed
into 1 KiB pages). Re-reading costs time that grows with the file, and the
cache holds several times the source size (one `duckdb::Value` per cell).
So the bounds are 1 MiB and 20,000 rows: up to there a copy misses the
budget, a re-read query stays fast, and a cache entry stays under the
32 MiB ceiling. The row bound keeps compressed xlsx (many cells per byte)
from being replayed at query time at 1 MiB of zip.
`reread_latency_cold_and_warm` (`tests/reread.rs`) covers cold and warm
re-reads.

## Normalisation rules

A sheet is read twice, one row at a time:

- **Pass 1** locates tables and decides column types. It holds a window of at
  most 40 non-blank rows (`LayoutOptions::window_rows`) plus one accumulator per
  column.
- **Pass 2** routes each row to its table, converts it and appends it.

Merged-cell filling and routing are deterministic, so both passes see the same
layout.

**Readers**

| Format | How it is read |
|---|---|
| CSV, TSV, `;`- and `|`-separated text | An RFC 4180 record reader written for this crate. It keeps blank lines and line numbers, which the `csv` crate does not. Encoding is taken from a BOM, then strict UTF-8, then a statistical guess (chardetng), which is recorded as a warning. The delimiter is the candidate that splits the first 64 KiB most consistently; a `.tsv` extension breaks ties towards tab. Decoding is streamed. |
| xlsx, xlsm | calamine's cell reader, streamed. The shared-strings table is the one whole-file structure in memory. Merged regions are read. |
| xls, xlsb, ods | calamine has no streaming reader for these, so a whole sheet is loaded. Such files are skipped with a reason above `ReadLimits::max_whole_sheet_file_bytes` (default 32 MiB). |
| Parquet, JSON | DuckDB (`read_parquet`, `read_json`) on the writer connection. Types come from the file or from DuckDB's inference; the layout rules do not apply. Column names are sanitised the same way. |

Cells past 1,024 columns and cell text past 32 KiB are cut, with a warning.

**Every sheet** of a workbook is read, hidden ones included (marked
`hidden`). Chart sheets are skipped.

**Layout**

1. **Column groups.** Columns that are empty over the whole first window
   separate side-by-side tables.
2. **Titles and notes.** Leading rows with at most a third of the widest row's
   cells are titles. They become the card's `title`. A thin row followed by two
   or more blank rows is a note, attached to the table above it, not a title.
3. **Header.**
   - The first remaining row is the header, unless it holds numbers, dates or
     booleans. Years from 1900 to 2100 are allowed in it. Without a header,
     columns are named `column_a`, `column_b` and so on, with a warning.
   - A following all-text row is another header row (up to 3) when the row
     above it has gaps or repeated values and the row below holds typed data.
   - Merged cells give each header cell its span. Without merges, an upper
     header cell spans right until the next filled cell. That guess is a
     warning.
   - Names join the header rows top to bottom: "2030" over "Q1" gives
     `2030_q1`, and the warning says so.
4. **Names.**
   - Lower-case, with non-alphanumerics folded to `_`.
   - A trailing `(kg)` or `[EUR]` becomes the column's unit. Units containing
     letters stay in the name (`weight_kg`); symbols do not (`Cost ($)` gives
     `cost`).
   - Duplicate names get `_2`, `_3`, with a warning.
5. **Blank rows** do not end a table when the next row fits it:
   - at least half the columns are filled;
   - each typed column gets a compatible value or a blank;
   - it is not an all-text row under typed columns (that is a new table's
     header).

   Otherwise the table ends and the row is looked at anew, which handles stacked
   tables and notes below a table. Blank rows that did not split a table are a
   warning.
6. **Excluded rows.** Each is a warning listing the rows:
   - Summary rows: the first cell is exactly *total, totals, subtotal, sub
     total, grand total, sum, average, avg* or *mean* (any case, optional
     colon), and the row has a number. A label that only starts with "Total" is
     excluded when its numbers equal the sums of the rows above. The warning
     says whether the excluded row matched those sums.
   - Repeated header rows.
   - In tables of three or more columns, rows with a single text cell (section
     labels, notes).
7. **Merged data cells.** Vertically merged cells in data rows take the merged
   value, with a warning giving the count.

**Types** are decided once per column from all of its values, never per row:

- **Numbers.**
  - Currency symbols and codes (`$`, `€`, `EUR`, ...) are stripped and kept as
    the column's unit. Mixed currencies keep the column as text, with a
    warning.
  - Values with `%` are stored as the number before the sign (`29.5%` is
    29.5), with a warning.
  - `(1,200)` and trailing minus signs are negative.
  - Decimal separator: the column's values must prove it. `1,234.5`,
    `1,234,567` and `12.75` prove `.`; `1.234,5`, `1.234.567` and `12,5`
    prove `,`.
    - If values prove both, the column stays text.
    - If nothing proves either, `1,234` is read as 1234. That guess is a
      warning (`InferOptions::ambiguous_comma_is_decimal` flips it).
  - Integral columns are `BIGINT`, others `DOUBLE`.
- **Dates.** ISO with or without time, year-first, month names (English), and
  `a/b/yyyy`. For `a/b/yyyy` the column decides:
  - Any first number above 12 means day-first; any second number above 12
    means month-first.
  - If both occur, the column stays text, with a warning.
  - If neither occurs, `InferOptions::ambiguous_date_order` decides (default
    day-first) and the warning says "dates ambiguous ... assumed day-first".
  - Two-digit years are a warning.
  - Any time part makes the column `TIMESTAMP`.
- **Booleans.** `true/false`. `yes/no` and `y/n` are also stored as booleans,
  with a warning.
- **Empty values.** In typed columns, placeholders (`-`, `n/a`, `null`, `#N/A`,
  ...) become NULL, with a warning giving the count and examples. Error cells
  likewise.
- **Mixed columns** stay text. When 80% or more of the values are numbers or
  dates, a warning names an offending value.

## Schema cards

A card is deterministic and bounded. It is built only for tables at or below
the caller's level, and `schema_cards` takes the names of the tables the fused
results touched (RFC §10).

It holds:

- the table name, source file (relative path), sheet, title and row count;
- per column: the name as it must be written in SQL (quoted when not a plain
  lower-case identifier, or when a reserved word), the type, the header as
  written, the unit, the NULL count and the values (below);
- the table's warnings (up to 8, each cut to 240 characters).

Values are shown only where SQL needs them:

| Column | Shown |
|---|---|
| Numbers and dates | min and max |
| Text with at most 12 distinct values | the full dictionary, so `region = 'EMEA'` is spelled as stored |
| Other text | the distinct count and up to 3 character-class shapes (`ID-0042` gives `A-9999`, `Tomas Deand` gives `Aa Aa`), never the values |
| Booleans | the type only |

Bounds: values are cut to 32 characters, at most 40 columns are shown, and the
rendered card is held to 4 KiB by dropping trailing columns, which are counted
as omitted. All bounds are in `CardOptions`. The statistics are computed at
ingest, so building a card reads no table data.

Example (`messy/totals_row.csv`):

```
table totals_row_csv_e482d5d8_s1t1 -- messy/totals_row.csv, sheet 'totals_row', 4 rows
  department VARCHAR values 'Finance', 'IT', 'Operations', 'Sales'
  headcount BIGINT range 12 .. 41
  cost BIGINT range 840000 .. 2310000
  _row INTEGER source row number
warning: 1 total/summary rows excluded (row 6: summary row 'Total' (equals the sum of the rows above))
```

## SQL validation and execution

This is a security boundary. Every layer has to hold on its own.

1. **Text checks.** Input over 16 KiB, a NUL byte, any comment or any
   placeholder is refused. Comments are found with the tokeniser, so `'--'`
   inside a string literal is fine.
2. **Parse** with `sqlparser` (DuckDB dialect). There must be exactly one
   statement, and it must be a `Query`. The checks below run on the parsed
   query (`Validated` keeps it), and the query is rendered from it again.
3. **Shape.**
   - Allowed: the body is a `SELECT`, optionally with a top-level,
     non-recursive `WITH`.
   - Refused: set operations (as on the Python aligner's model path), `WITH`
     below the top level, `SELECT INTO`, `TOP`, FROM-first syntax, locking
     clauses, `FETCH`, `SETTINGS`/`FORMAT`, pipe operators, any `LIMIT` that is
     not `LIMIT n [OFFSET m]`, and every DDL/DML/utility statement (`PRAGMA`,
     `ATTACH`, `COPY`, `INSTALL`, `LOAD`, `SET`, `CALL`, `EXPORT`, `EXPLAIN`,
     ...).
4. **FROM.**
   - Only plain tables, derived subqueries and nested joins.
   - Refused: table functions (`read_csv`, `glob`, `range`, `query`), string
     or file paths as tables, `TABLESAMPLE`, `PIVOT`/`UNPIVOT`, and hints.
   - Every table name has a single part, so `main.t` and
     `information_schema.tables` are refused. It is a plain or double-quoted
     identifier, compared case-insensitively.
   - Table and CTE names must be ASCII letters, digits and underscores (every
     stored name is). Anything else is "unknown table". This keeps Rust's
     lower-casing and DuckDB's case folding in exact agreement (the Kelvin
     sign U+212A lower-cases to `k` in Rust) and stops a CTE named like a
     path.
5. **Names and scope.**
   - A name resolves to a CTE in scope or to a table the caller's level may
     read. Scoping is exact: a CTE body sees only the CTEs before it.
   - An unreadable table is refused with exactly the message of a missing one
     (`unknown table 'x'`), so the refusal is no existence oracle.
   - The registry tables are never readable.
6. **Functions.**
   - Only unqualified, unquoted, ASCII names on `ALLOWED_FUNCTIONS`: aggregates,
     window functions, maths, text, dates and conditionals. Nothing that reads
     files, settings, variables or the catalog, or runs SQL.
   - Lambdas and function parameters are refused, and so is a subquery as a
     function's sole argument.
   - A test checks every allow-listed name against `duckdb_functions()`: each
     is a scalar, aggregate or window function or a keyword DuckDB's parser
     rewrites, never only a table function.
7. **Row cap in the statement.** `LIMIT` is set to
   `min(given, max_rows + 1)`, and the statement is rendered from the AST.
   The original text is never run.
8. **DuckDB's own parse** of the rendered statement (`json_serialize_sql`, which
   parses without running) is walked again:
   - exactly one `SELECT`;
   - every `BASE_TABLE` unqualified and readable (or a CTE);
   - no `TABLE_FUNCTION`, set operation, recursive CTE or pivot;
   - every `FUNCTION`/`WINDOW` either an operator whose name is all symbols
     (`||`, `~~`, `//`) or on the allow-list. A word-named function DuckDB
     marks as an operator (`like_escape` for `LIKE ... ESCAPE`) still needs
     the allow-list; `column.method()` arrives with the column as a schema and
     is refused as qualified;
   - every table and function name ASCII.

   So a disagreement between sqlparser's parse and DuckDB's cannot smuggle a
   table or a function through.
9. **Engine.** The statement runs on a connection of a read-only DuckDB
   instance:
   - external access off;
   - extension autoload and autoinstall off, community extensions off;
   - `max_temp_directory_size = 0B` (no spilling);
   - memory limit (`StoreOptions::query_memory`, default 256 MB) and threads
     (default 2);
   - `lock_configuration = true`.

   A test runs `read_csv`, `COPY`, `CREATE`, `INSERT`, `SET`, `INSTALL`,
   `LOAD` and `ATTACH` directly on this instance, skipping validation, and all
   of them fail.
10. **Caps while fetching.**
    - A watchdog thread interrupts the statement at `timeout` (default 10 s).
    - Rows stop at `max_rows` (default 200) and bytes at `max_bytes` (default
      256 KiB). `truncated` says which cap stopped them.
    - When the row cap cuts a result, `SELECT count(*)` over the uncapped query
      gives `total_rows`. It passes the same DuckDB check and the same
      deadline.

The result carries the tables read, each with its file, sheet and warnings, so
an answer built on a table with warnings can be flagged instead of being
silently wrong.

**Adversarial tests** (`src/sql/validate.rs`, `src/sql/exec.rs`,
`tests/store.rs`) cover:

- statements of every kind, and stacked statements;
- comments, including inside literals;
- file paths, URLs, table functions and `LATERAL` table functions;
- qualified and catalog names, and registry tables;
- `query()` and `query_table()`, `json_execute_serialized_sql`, `getenv`,
  `current_setting` and `getvariable`;
- set operations;
- a level-5 table reached from level 0 through quoting, upper case,
  `IN (subquery)`, scalar subqueries, joins, derived tables, `EXISTS`, CTEs and
  a CTE forward reference shadowing the table name;
- nested and recursive `WITH`;
- placeholders, lambdas and a `LIMIT` subquery;
- found in review and closed: `DESCRIBE`/`SUMMARIZE`/`SHOW` and `TABLE x`
  and `FROM x` as subqueries over another level's table; `'HOME'.getenv()`
  method syntax (which only the DuckDB layer sees as a function); functions in
  `SELECT * REPLACE`, `ORDER BY`, `HAVING`, `WINDOW` and `OFFSET`; Unicode
  table, CTE and function names; `unnest` and `POSITIONAL JOIN`;
- the timeout (a three-way cross join interrupted at 500 ms), the memory limit
  (a 9-million-string hash at 32 MB fails with DuckDB's out-of-memory error),
  and the row and byte caps.

## Build cost

The bundled DuckDB is compiled from C++ source on a clean build. It is the
slowest and most memory-hungry part of the workspace build: cap the jobs
(`-j 2` or `-j 3`, `NUM_JOBS`), since an unrestricted parallel build can run
out of memory, and expect several GB of build artefacts. The DuckDB build
script also reruns, in full, when the dependency graph or `NUM_JOBS`
changes.

DuckDB is by far the largest dependency of the node binary, and should be
weighed as such. Not tried: building DuckDB without the parquet and json
extensions (Parquet and JSON ingest would then need another reader), or
linking a system `libduckdb`.

Setting
`[profile.dev.package.libduckdb-sys] debug = false` in the workspace would
likely cut the debug artefacts severalfold. It was not done, because the
workspace manifest is shared.

## At rest

`StoreOptions::key` takes the node's master key (`secrets::StoreKey`). With it, everything the store
writes is encrypted; without it (`None`), the files are plaintext as before. A store made one way does
not open the other way: `Error::Key(KeyProblem::{KeyRequired, WrongKey, NotEncrypted})`, fixed
messages that never contain the key or the statement that held it.

Threat model: this protects files at rest from another OS user, a stolen disk, backups and sync
tools; it does not protect against malware running as the same user while the node is unlocked.

- **Registry** (`*.registry.sqlite`, small re-read files, skipped and failed files): SQLCipher, key
  `derive("tabular/registry/sqlcipher")` in raw form (no PBKDF2), set as the first statement of the
  connection and checked by reading the schema; `cipher_page_size = 1024` on every open (the page
  size is not in an encrypted header); `temp_store = MEMORY`. The rollback journal is encrypted by
  SQLCipher too.
- **DuckDB file** (large files): DuckDB's native encryption, key `derive("tabular/duckdb")`. An
  encrypted file can only be attached, so keyed instances are in-memory instances that
  `ATTACH ... (ENCRYPTION_KEY ...)` the file as `stored` and `USE stored` (per connection, so every
  clone of the shared reader does it). The query instance sets `enable_external_access = false` and
  `lock_configuration = true` after the attach, not at open, and attaches `READ_ONLY` (an in-memory
  instance cannot itself be read-only). The lock-down tests run with and without a key.
- **Cipher**: AES-256-GCM (`duckdb_databases().cipher` = `GCM`). The write-ahead log is encrypted
  (a log left by a killed process holds no marker, and recovers with the key). Spill files are
  **not** encrypted by DuckDB's default (`temp_file_encryption = false`: a spill file held the test
  marker in plain), so keyed instances set `temp_file_encryption = true` (verified: no marker in
  the spill file) and send spills to `<store>.duckdb.tmp`, beside the store, not the working
  directory. Query instances cannot spill at all (`max_temp_directory_size = 0B`), and the re-read
  path's in-memory instance writes nothing to disk (same cap; the tests find no `.tmp` anywhere).
- **Writing needs `force_mbedtls_unsafe`.** DuckDB writes encrypted files only with OpenSSL, which
  ships in its `httpfs` extension. Autoload is off and the node must not download code at run time
  (with autoload on, the first write fetches `httpfs` from the network, and it worked on a machine
  that had it cached). Without it the first write fails with: `Invalid Configuration Error: DuckDB
  currently has a read-only crypto module loaded. Please ensure httpfs is loaded using LOAD httpfs,
  or for DuckDB database files consider READONLY mode. To write an encrypted database or parquet
  file that is NOT securely encrypted, one can use SET force_mbedtls_unsafe = 'true'.` The writer
  and the file creation therefore `SET force_mbedtls_unsafe = 'true'` (readers do not need it). What
  that gives up, from DuckDB's source (`third_party/mbedtls/mbedtls_wrapper.cpp`): the GCM nonces
  of blocks and WAL entries, the file's salt and its key id come from a PCG32 generator seeded with
  64 bits from the OS, not from the OS generator directly; and mbedtls' AES is table-based, so not
  constant-time against a local cache-timing observer. Nonces are stored in the clear and only need
  to be unique; the key is ours (HKDF over an OS-random master key) and is not weakened.
- **Stays plaintext**: the file names `tabular.duckdb`, `.registry.sqlite`, `.wal`; file sizes and
  timestamps; the DuckDB main header (magic, version, block size, salt, nonces). The source files
  themselves are the user's and are not touched.
- **Cost.** The encrypted file's per-block tag and nonce fit in DuckDB's block slack, so a keyed
  store is the same size as a plain one; ingest and query times are about the same
  (`tests/at_rest_bench.rs` compares the two modes).

## Not done or unverified

- **Nothing calls a model.** Wiring cards and SQL to the relay is the `aligner`
  and `relay` crates' job. The local rule-based parser of RFC §8.2 (for when
  decision 4 is declined) is not written.
- **In-place querying of large xlsx and Parquet (decision 7)** is only a seam,
  described above. No threshold is chosen.
- **Memory ceilings.** The streaming design bounds pass 1 and pass 2 by the
  window and by one row at a time. calamine's shared-strings table for xlsx is
  whole-file. xls, xlsb and ods load a whole sheet, so they are size-capped.
  DuckDB's writer memory is capped at 512 MB.
- **Write blocking.** Queries wait while a file's pass 2 runs.
- **Layout heuristics** are tested on the eval corpus and the fixtures in
  `testdata/fixtures` (`scripts/make_fixtures.py`), not on a broad collection of
  real spreadsheets. Known limits:
  - Column groups come only from a sheet's first window.
  - An all-text table with an unnamed column cannot have a multi-row header
    detected.
  - An all-text header-less list is read as header plus data.
  - xlsx number formats are not read, so a percent-formatted cell holding 0.3
    stays 0.3, unlike the text `30%`, which is stored as 30.
- **Formats.** xls and xlsb are wired through calamine, but no fixture tests
  them. JSON is supported as DuckDB reads it: nested values stay STRUCT or
  LIST, with no flattening. Encoding detection is this crate's own, not the
  text path's, because the brief said not to reuse in-flight crates; RFC §8.2
  wants them shared.
- **The function allow-list** was written by hand, checked against the
  forms the tests use and against `duckdb_functions()` (every name is an
  ordinary function). An allowed DuckDB function could still have a side
  channel nobody here knows of. The engine layer (no external access, read-only,
  locked configuration) is the backstop.
- **At-rest encryption** (RFC §10) is not done: the DuckDB file is plain.
- **Storage of small files** is fixed by re-reading them (above). Files
  just above 1 MiB are still copied at more than the budget. A cache hit
  checks size and mtime, not the hash: a file rewritten with the same size and
  mtime (to the nanosecond) while cached is answered from the cached rows. The
  SQLite registry, like the DuckDB file, is not encrypted.
- **Execution accuracy** is tested with SQL written by hand from the cards,
  not by a model; it is the ceiling of this path, not a model's score.
