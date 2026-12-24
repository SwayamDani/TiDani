# aligner

The node binary (RFC 0002 §14.2): it wires `index`, `ingest`, `convert`, `code`, `tabular`,
`embed`, `retrieve`, `relay` and `governor` into a working node that the agent starts with
`aligner serve --sources-file <file> --host 127.0.0.1 --port <port>`, exactly as it starts the
Python aligner.

## Architecture

```text
                        agent / desktop app                    cloud (relay WebSocket)
                               │ X-Admin-Token                        │ retrieve frames + grants
                               ▼                                      ▼
  ┌───────────── aligner serve (one process, one Index) ───────────────────────────────────┐
  │  api.rs (axum, 127.0.0.1)          relay::RelayClient ── Responder ── handler.rs       │
  │    │                                   │  ClassificationSync ─▶ levels::Rules          │
  │    │                                   │  profile.rs (node_stats / node_profile)      │
  │    ▼                                   │  access.rs (append-only access.log)          │
  │  ingestor.rs ── governor (bounded queue, background-priority workers)                 │
  │    ▲  reconcile scans (start, every 10 min, on demand)       │                         │
  │    ▲  notify watcher → debouncer (hints: "re-examine path")  ▼                         │
  │    └──────────────────────────────────── pipeline.rs (one file per job)               │
  │                                            │ admission (ingest)                        │
  │                                            ├─ text / Markdown → ingest::document      │
  │                                            ├─ code → code::analyze                    │
  │                                            ├─ documents, non-UTF-8 → convert worker ──┼─▶ aligner convert-worker
  │                                            ├─ spreadsheets / CSV → tabular (DuckDB)    │   (same binary, heap cap,
  │                                            │      + their text via the convert worker  │    timeout, isolated)
  │                                            ├─ chunk (ingest::Chunker, model budget)    │
  │                                            ├─ embed new texts (ingest embedder, int8)  │
  │                                            └─ Index::index_file (one transaction)     │
  │  node.rs: Index (SQLite + sign-bit vectors), tabular Store, query embedder,           │
  │           Retriever, sources.json registry, .swarmignore, Rules                       │
  └────────────────────────────────────────────────────────────────────────────────────────┘
```

Two embedders, as the governor README requires: the **query** embedder is loaded in
`Node::open` on the main thread (normal priority, `Budget::query_threads`); the **ingest**
embedder is loaded lazily by the first file job, on a governor worker, so ONNX Runtime's pool
inherits the background priority.

## The pipeline (one file, `pipeline::examine`)

1. `.swarmignore`d (or outside a file source): its ledger row is removed.
2. `stat`. Gone: the row (and the file's tables) are removed. Same size, mtime and level as the
   ledger: nothing to do.
3. A new path whose content a ledger row holds under a path that no longer exists is a move:
   `rename_file` keeps the chunks, postings and vectors (watcher renames and moves made while
   the node was stopped both end here).
4. Admission (`ingest::admission`): refusals are `skipped` with the refusal's reason; images
   are `skipped: no_text_layer`.
5. Tabular files (`csv tsv tab json jsonl ndjson xlsx xlsm xls xlsb ods parquet`) go to the
   tabular store in its own transaction; their text is also indexed (Parquet has none).
6. Routing: documents (`FileClass::Document`), non-UTF-8 text and spreadsheets/delimited text go
   through the **convert worker** (`aligner convert-worker`, the same binary; heap ceiling via
   `convert::alloc::Limited`, wall-clock timeout); code through `code::analyze` (symbol chunks,
   line fallback); text and Markdown through `ingest::document`.
7. Chunking at the model's token budget (400, shrunk to fit a smaller model); levels per chunk
   from the rules (line ranges for files whose offsets are the file's own bytes, the strictest
   level of the file otherwise); band = level tier (A..G, H and above in one band).
8. `prepare` → `chunks_needing_vectors` → embed in batches of 8 (with `ctx.check()` between) →
   `attach_vector` (zero-padded to a multiple of 32 dimensions) → `index_file`.
9. Failures are `failed` with the reason (converter kind and message, `io`, `timeout`,
   `internal_error`); a conversion killed by the node's own shutdown is not recorded.

Settling: after a file job finishes the ingestor is marked unsettled. A thread polling every
250 ms submits a governor job (class `Compact`, key `settle`) once nothing is queued, running or
being scanned; it truncates the index WAL (`Writer::settle`) and checkpoints the DuckDB store. If
readers kept the WAL from being truncated the mark is set again and the job retried; on an error
it is logged and not retried. `Ingestor::idle()` is false while the mark is set or the job is
queued or running, so `/reindex/pending`'s `in_progress` and `aligner index` turn to idle only
after the stores have settled. `aligner serve` settles once more at shutdown, after the HTTP
server and the relay have stopped.

Levels: `levels::Rules` is the relay's `RulesTarget`; resolution is the Python
`SecurityManifest`'s (whole-file rule, else line ranges, else nearest folder, else a link's
folder), except that an uncovered file takes `ClassificationSync::default_level()` (`ZZ` until the
first sync, then `A`). After a rule change every indexed file whose stored level differs (and
every file with line ranges) is re-examined with `force`; unchanged texts keep their vectors.

## Local API (127.0.0.1, `X-Admin-Token` from `~/.swarm/aligner/.admin_token` except `/health`)

| Route | Shape | Notes |
|---|---|---|
| `GET /health` | Python's fields (`status`, `phase` `indexing`/`ready`, `chunk_count`, `reindex_in_progress`, `last_reindex`, `min_clearance`, `relay_auth`, `relay_problem`, `manifest_version`, `node_id`, `last_ingest`) plus `ledger`, `governor`, `model`, `classifications_synced` | No `loading_model`: the model loads before the port opens |
| `POST /reindex?full=` | `{queued, full}`; 409 while busy | `full` re-reads every file (unchanged texts keep their vectors) instead of wiping the index |
| `GET /reindex/status` | `{in_progress, last_completed, last_result, progress{done_chunks,total_chunks,phase,pct,unit}}` | progress counts **files** (`unit: "files"`) |
| `GET /reindex/pending` | `{count, created, changed, deleted, in_progress, checked_at}` | stat-only, cached 10 s |
| `GET`/`PUT /swarmignore` | `{content}` / `{content, hint}` | a save also reconciles, so newly excluded files leave at once |
| `GET /security/manifest` | `{version, manifest}` | |
| `GET /security/retag/status` | `{in_progress, total, done, changed}` | |
| `GET /security/tree?path=&limit=` | `{root, files[{key, rel, size, mode, reason}], total, truncated}` | mode from `shared/.../file_classes.json` |
| `GET /security/file?path=&max_lines=` | `{path, mode, reason, lines[{n,text}], total_lines, truncated}` | |
| `GET`/`POST /sources`, `DELETE /sources/{id}` | as Python (409 `{detail:{message, reason, existing_path}}`) | `POST` registers and watches, does not read |
| `POST /sources/ingest` | 202 `{path, status: "started"}` | |
| `POST /sources/link`, `GET /sources/links` | as Python | links in `links.json` |
| `POST /gdrive/sync` | 202 `{status: "sync_started"}`, or `{status: "not_configured"}` without a server URL and device key | Google Drive: [`gdrive` README](../gdrive/README.md) |
| `GET /gdrive/status` | `{configured, state, files, indexed, skipped, failed, pending, last_pass_unix, next_pass_unix, last_error}` | new |
| `GET /ledger` | `{indexed, skipped, failed, stale, chunks}` | new |
| `GET /ledger/files?status=&after=&limit=` | `{files[{file_id, path, rel, status, reason, size, converter, level, indexed_at}], next_after}` | new, pageable |
| `GET /governor` | `{text, status, queued, running, done, …, budget}` | new |
| `POST /governor/pause`, `/governor/resume` (`{for_seconds?}`), `/governor/auto` | `{text}` | new: owner override |
| `GET`/`PUT /egress` | `{stats, profile, bloom, log_watch}`; `PUT` takes any subset (unknown keys are refused), applies at once to the live connection and saves to `egress.json` (a failed save is a `warning`) | new: the owner's switches, see "Egress"; the agent forwards both |
| `GET /search?q=&level=&k=&type=&verticals=` | `{level, results, source_names}` | new, local testing; the relay's handler at `level`; `source` and `source_names` in the off-device form `<root folder name>/<path under the root>` (`~` for a root that is the home directory or above it), as the relay sends them, never absolute |

`/ledger/files` and `/security/tree` keep absolute paths on purpose: they are the owner's file
browsers and act on files on the owner's own machine; they are never sent to the cloud.

Not ported: `/connectors/…` (the cloud serves them), the code/text/tabular
`…/health` sub-routes and `POST /tabular/reindex`, `/tabular/cache/clear` (neither the agent nor
the desktop app calls them; the agent's forward list is in `node/crates/agent/src/aligner.rs`).

## Logs

Every log event of the node is `nodelog::event(level, "fixed message", &[fields])`; the message is
a `&'static str` (nothing is interpolated) and each field is `local` or `stream`:

- `stream`: counts, durations, enum states, model identity, version numbers.
- `local`: paths, file names, SQL, query text, error strings, anything derived from content or
  names.

Two sinks. **stderr** (the agent appends it to the owner-only `~/.swarm/logs/aligner.log`) gets the
whole line, local fields quoted and escaped (a newline in a value cannot start a line); paths there
are in the results' form where the code has a root and a path. **The relay's `LogBuffer`**, the one
streamed as `log_line` frames while the owner allows watching, gets the message and the stream
fields only; a local field leaves no trace, not even its name. One `Arc<LogBuffer>` is made in
`serve` and handed to `RelayParts.logs` and to `nodelog`; `LogBuffer::record_ready` marks the point
the node is listening.

`tracing` events (the relay crate and its libraries) are routed into the same logger by a small
`tracing::Subscriber` in `nodelog` (no `tracing-subscriber`), info and above. All of an event's
fields are local, except numbers named in `nodelog::STREAM_FIELDS` (`count`, `dropped`, `failures`,
`retry_in`, `version`, `rules`, `platform`, `workspace`, `code`; `kind` as a short word). Only
events whose target is the relay crate keep their message in the buffer (a test checks that those
messages are string literals); an event from any other crate becomes "event from a dependency" with
the crate's name, since a dependency's message may quote a URL.

Tests: `nodelog` unit tests (planted markers in local fields, in tracing fields, in a dependency's
message; none in the buffer or the serialized frames), `tests/private_logs.rs` (real retrievals
about a file with a marker in its name and a question with a marker; the buffer never holds either).

## Access log

`~/.swarm/aligner/access.log`, owner-only, one record per retrieval (served or refused): request
and grant id, level, mode, verticals, result and source counts, outcome. No query text, result
text or path. Each line is `v1.<base64url(nonce || ciphertext || tag)>`: ChaCha20-Poly1305 (ring)
under the key derived from the storage key for `secrets::purpose::ACCESS_LOG`, a random 96-bit nonce
per record, associated data `tidani access.log v1`; the file shows only its line count and sizes.
`aligner access-log [--home DIR] [--tail N]` decrypts it with the storage key (as `status` obtains
it) and prints one JSON line per record; a line that fails to authenticate prints
`{"error": "line N: ..."}` and the rest are still printed. `serve` opens the log with a copy of the
storage key and drops the copy once the log is open.

## Mentions and cards (RFC 0002 §10)

`source_mentions` are resolved (`mentions.rs`) case-insensitively and exactly against the file
name, its path under the root, that path in the results' form and its absolute path, among files
whose lowest chunk level is at or below the grant's level only (index ledger rows and the
tabular store's records); a file above the level is never listed or compared. A mention that
resolves nothing is the same as no mention (the same search and answer, so the answer cannot say
which names exist above the level). When files resolve, the search runs with the widest `k`
(`retrieve::MAX_K`) and keeps only their hits, cut to `k`; the retriever's per-file cap (2) still
applies inside it, so a pinned file returns at most two chunks per list. Schema cards in `search`
mode come only from the files of the text and code hits being returned (the top `k` sent); with
`tabular` alone, from the top `k` of one search. `schema` mode with `full` stays the explicit
request for every table at the grant's level (not pinned). Tests: `tests/mentions.rs`.

## Egress: what leaves the device unasked

Besides answers to grants, the node sends four kinds of frame on its own to the cloud. Each
is built on this device from the index; none holds file text, paths or file names in the
clear.

| Frame | Holds | Size bound | Sent | Owner switch |
|---|---|---|---|---|
| `node_stats` | per band (at most 8, cut by the node's levels): file counts by type (at most 64 types) | 8 bands x 64 types at most | on connect, then when it changed (checked every 60 s) | `stats` |
| `node_profile` v2 | per band (actual lowest and highest chunk level), one int8 centroid (dimension bytes) of the band's chunks; bands under 20 chunks left out | 8 bands x dimension bytes | as `node_stats`; the only version sent to a cloud that never sent a `routing_key` | `profile` |
| `node_profile` v3 | per band: up to 16 centroids (each with the chunk count it averages, at least 20) and two keyed Bloom filters, `terms` (identifier-like terms of the band's chunks) and `names` (names of files whose lowest chunk is in the band) | terms filter at most 32 KiB, names filter at most 8 KiB, centroids 16 x dimension bytes per band; the whole frame at most about 620 KB (limit 1 MiB) | as `node_profile` v2, only on a connection where the cloud sent a valid `routing_key` with `profile_version >= 3`; otherwise v2 | `profile` for the frame, `bloom` for the two filters |
| `log_line` | the node's own log lines, the fixed message and the streamable fields only (see "Logs": no paths, SQL, question or error text) | 200 lines buffered | only between an admin's `watch_start` and `watch_stop`, and only while the owner allows it | `log_watch`, **off** by default |

A `stats` or `profile` switch that is off sends the frame's empty form once per connection (no
bands: "nothing to say"), so what the cloud kept earlier is replaced, and then nothing more until
it is switched back on. With `bloom` off a v3 profile still carries the centroids but no filters,
and none are built. With `log_watch` off the relay ignores `watch_start` (and says so in the local
log), and turning it off ends a watch in progress within the forwarder's poll (0.3 s).

Switches are read from `~/.swarm/aligner/egress.json` at start
(`{"stats": true, "profile": true, "bloom": true, "log_watch": false}`, owner-only, written
atomically) and changed with `PUT /egress`; the change reaches the live connection at once, even
if saving fails (the answer then carries a `warning`). No file means the defaults and a missing
key its default; a file that exists but cannot be read or parsed (or holds an unknown key) turns
**all four off** and is logged, so a broken file never re-enables what the owner turned off.

What a Bloom filter says. A filter holds 16-byte keyed hashes (HMAC-SHA-256) of terms, not the
terms. The key of each filter is derived from the workspace's routing key, the filter's kind
and the band's two level labels, so a filter is meaningful only to someone who holds the routing
key: the cloud router (which uses it to ask "does this node hold this identifier at a level the
asker may read") and the nodes of the same workspace, if one of them were given a filter. The
routing key is held in memory only; it is never logged, written to disk or put in a frame, and
a filter built under another key matches nothing beyond its false-positive rate (about 1%).
Without the key a filter reveals only its size and fill, hence roughly how many terms it holds. Each band's
filters are separate and bounded by that band's chunk levels, so a term that occurs only in
chunks at a higher level never appears in a band a lower-level asker can read. A filter cannot
delete: a profile is never sent with filters built before a chunk removal (a removal may be a
file whose level was raised, or one the owner deleted); the node rebuilds them first, so a
deleted or raised term leaves the lower band at the next profile computation (at most 60 s).

## CLI

```text
aligner serve [--sources-file FILE] [--host 127.0.0.1] [--port 8000] [--home DIR] [--model-dir DIR]
aligner index [PATH...]           one-shot: add PATHs as sources, reconcile, wait, print ledger counts
aligner search QUERY [--level A] [--k 5] [--type search|keyword] [--verticals text,code,tabular]
aligner status                    a running node's /health, else the stores' state without the model
aligner access-log [--home DIR] [--tail N]   the decrypted access log, one JSON line per record
aligner convert-worker            internal: the isolated converter
```

Model directory: `--model-dir`, else `SWARM_MODEL_DIR`, else `model/` beside the binary, else
`~/.swarm/aligner/models/embed`. Its identity is checked against the index's `meta`; a mismatch
stops the node with a message naming the index directory to move aside.

## Tests

`cargo test -j 2 -p aligner`: unit tests (sources registry, `.swarmignore`, level resolution,
stats bands, dates, routing policies, egress settings), `tests/routing_export.rs` (the v3 profile
from a real small index: level isolation, keying, opt-outs, centroids against the codes, rebuild
after deletes, size caps, `/egress`) and `tests/e2e.rs`, which uses the vendored tiny model
(`node/crates/embed/testdata/tiny`) and the real convert worker of this binary.

## Design notes

- **Tabular answers in `search` mode are schema cards.** A `search` frame has no field for
  model-written SQL, so the tabular vertical returns schema cards (rows only in `sql` mode).
- **WAL hygiene.** Passive checkpoints copy the index's write-ahead log into the database but
  never shrink the file, and the writer truncates it only above 32 MiB, so a few MB could sit
  beside the index after ingest. The node settles (`Writer::settle`) when its queue goes idle and
  at shutdown, and `/reindex/pending` reports `in_progress` until it has. DuckDB leaves no `.wal`
  (each write opens and closes its instance, which checkpoints).
- **Small spreadsheets are re-read, not copied** (tabular README): a corpus of small sheets
  creates no DuckDB file at all.
- **Fixed costs.** Vector files grow by at least 256 slots, and the tabular registry stores cards
  and plans zstd-compressed in 1 KiB pages. An empty node's fixed cost is mostly one 4 KiB SQLite
  root page per table, index and FTS5 shadow table; it matters only for very small corpora.
- **Chunks.** The node makes 400-token chunks. A table of at least 3 rows gets chunks of its own,
  so its vector is not diluted by the surrounding prose.
- **Per-file cap.** One file takes at most 2 results per list on the first walk (retrieve README),
  so a second relevant file gets a slot.
- **Admission of shared folders.** Admission does not apply an enclosing repository's
  `.gitignore` to a shared folder that repository ignores (`ingest::Admission::check_shared_file`),
  and spreadsheets are not refused as binary by the content sniff.
- **Wire.** `retrieve_response.match_state` is the retriever's state in `search` mode (`match`,
  `weak`, `no_match`; null when a list was incomplete or in other modes;
  `relay::retrieval::shape` turns a match/weak answer left empty into `no_match`).
  `metadata.match` (`match` or `weak`) is on every text/code result and schema card. A
  spreadsheet that changed since indexing answers `sql_error` with `error_kind: stale`. Results
  sent through the relay name their file `<root label>/<rel path>` (`paths::wire_source`: the
  shared folder's own name, or `~` for the home directory or above); local search
  (`aligner search`, `/search`) keeps the absolute key.

## Routing export design

The router is checked offline in process with the same tokeniser, keys and Bloom code the cloud
uses; a question reads only bands whose `hi` is at or below its level.

- **Several centroids per band.** A codebook of a few k-means centroids per band routes topical
  nodes better than one centroid, and trained k-means beats untrained code-bit bucketing (LSH) at
  equal size. Past a handful of centroids nothing more is gained, so the node caps the codebook at
  8 (`MAX_CODEBOOK_K`).
- **The Bloom gate lane.** Exact-identifier and file-name questions are what centroids route
  worst; the `terms` and `names` filters let the router add the node that holds the identifier or
  file name. Paraphrase questions have no gate terms and rely on the centroids.
- **The cloud router agrees with the node.** A dump of each node's v3 profile as sent, the routing
  key and every question with the node-side result run through the cloud's router and wasm
  tokenizer give the same gate terms, lane matches and rankings (RFC 0002 §9.3).
- **False positives.** Filters target a 1% false-positive rate; small filters run below it because
  of the 25% headroom for incremental adds and the 64-bit floor.
- **Size.** When a band's terms filter reaches its 32 KiB cap, the most common terms are dropped.
- **Rebuild cost.** A profile is rebuilt before it is sent after any removal, at most once a
  minute, so constant churn costs a bounded share of one core.

## At rest

Threat model: the encryption protects files at rest from another OS user, a stolen disk,
backups and sync tools; it does not protect against malware running as the same user while the
node is unlocked. Details and the test for each claim: [`docs/security.md`](../../../docs/security.md).

- **Key.** One 256-bit storage key per computer, made on first use, kept in the OS keystore
  (`secrets::keystore`); each store derives its own key from it (HKDF-SHA256). `serve
  --secrets-stdin` takes it from the agent on stdin; run by hand, the node reads the keystore
  itself (`crate::keys`). With no keystore the node refuses to start unless `TIDANI_HEADLESS=1`
  chose the 0600 key file under `~/.swarm/agent/secrets`, which does not protect a stolen disk.
  `GET /health` reports `at_rest.key_store`. There is no plaintext mode in the binary.
- **Stores.** `index.db` and its WAL: SQLCipher (index README, "At rest"). Vector files `.b1`,
  `.i8`: AES-256-CTR, length-preserving (same). Tabular registry: SQLCipher; DuckDB file: its
  native AES-GCM encryption, WAL and spills included (tabular README, "At rest"). `access.log`:
  ChaCha20-Poly1305 per record (above). `gdrive.state` (Drive file ids, names, hashes): AES-256-GCM
  under the `gdrive/state/aead` derivation (gdrive README). Plaintext: the vector slot owners and levels,
  `sources.json`, `links.json`, the rules, `.swarmignore`, `egress.json`, `serve.json`, the admin
  token, the model.
- **Permissions.** `Home::create` sets the process umask to 077 and makes the home and the index
  directory 0700 (a protected DACL on Windows, untested), tightening any file there to 0600; the
  node does not start if it cannot. `serve` turns core dumps off first (`secrets::harden`).
- **Key loss.** A store that does not open with the key (keystore entry removed or replaced, an
  index from another computer, or one from before encryption) stops the node with a message: move
  `~/.swarm/aligner/index` aside and start again; the index is rebuilt from the files. Nothing is
  migrated; an old unencrypted index is rebuilt the same way.

## Not done

- **Response-level match state:** the frame has no field for it, so only `metadata.match` per
  result carries the state; needs a field in `swarm_contracts.retrieve`.
- **Re-chunking existing indexes:** an index keeps its old chunks (no table chunks) until a file
  changes or a full reindex (`POST /reindex?full=true`); the ledger has no chunker version.

- **Model change protocol (§6.3):** a different model is refused at start with a clear message
  naming the index to move aside; rebuilding beside the old index and swapping is not built.
- **Routing export (RFC 0001 §10.2, RFC 0002 §9):** `node_profile` v3 (several centroids and
  two Bloom filters per band) is built and checked against the contract, not against a running
  cloud. A renamed file keeps its chunks, so its new name reaches the names filter (and the old
  one leaves it) at the next rebuild only (a move is not an add). The idle `routing` job rebuilds
  at 5% of chunks removed (at least 32), on an overflowing add, a key change, a band whose level
  bounds moved, or 30 minutes after a change; before sending, any removal since the last build
  forces a rebuild (level rule).
- **SQL in `search` mode:** no wire field; schema cards only (see above).
- **`broad` and `aggregate` query types** run as ordinary searches.
- **Google Drive:** see the [`gdrive` README](../gdrive/README.md), "Not done"; the other routes listed above as not ported.
- **Ingestion events are not logged one by one:** the pipeline records outcomes in the ledger, not
  in the log, so the streamed log is mostly start-up, relay and error events.
- **Per-file cap under a pin:** a pinned file returns at most two chunks per list (the cap is the
  retriever's configuration, not per request).
- **At rest, not yet:** the local log (`~/.swarm/logs/aligner.log`) is owner-only, not encrypted;
  DuckDB writes through its mbedtls fallback (`force_mbedtls_unsafe`; tabular README); Windows
  crash dumps are not turned off; macOS and Windows keystores untested.
- `/reindex/status` progress counts files, not chunks (field names kept).
- **Watcher scale:** `notify`'s recursive inotify watch on very large trees, and macOS/Windows,
  untested; the periodic scan (10 min) is the fallback.
- **Retag** re-reads (re-converts) every file whose level changed; unchanged texts keep their
  vectors, but a large retag costs conversion time.
- The release binary was built with LTO off (memory cap); the shipped profile (LTO, one codegen
  unit) was not built.
- Not run on macOS or Windows.
