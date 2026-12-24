# RFC 0002: Aligner index, accuracy and routing compatibility

Status: draft for review, 2026-11-11. Nothing here is implemented.

Scope: a new Rust aligner replacing `aligner/` (§14), `shared/` contracts, the node agent's launch of it, the client's local-aligner calls, and the router in `cloud/workers/control` for §9 only.

There are no customers and no deployed indexes, so nothing here carries migration or compatibility work: the local API, the relay frames and the index format may all change, provided the cloud and the client change in the same step.

## 0. Summary

The review of 2026-11-11 found that the aligner misses its four goals for structural reasons, not for lack of polish. Three separate stores (Chroma, a hand-rolled BM25 table, an offset store) are updated without a shared transaction, which is where the stale and wrong passages come from. The same three stores are why the index is many times the size of the text it indexes.

This RFC replaces them with one transactional index store, rebuilds ingestion around a document model and a per-file ledger, moves the embedding runtime off torch, gives retrieval one scoring contract with a real "nothing found", and makes the node export what a centroid-plus-Bloom router needs as a by-product of the index instead of a separate sampling job.

Targets, each checked by the phase gates in §11:

| | Target | Basis |
|---|---|---|
| Index size relative to source files, corpus average | at most 0.25× of the files | Budget in §3.7 |
| Index size for plain text and code, the hardest case | 0.15–0.3× | Estimate from §3.7 |
| Idle memory | under 0.35 GB | No torch, no in-memory keyword index |
| First query after a write | no stall | Keyword index is on disk and incremental |
| Edited file serves old text | Impossible by construction | One transaction per file, read-time check |
| Edited file serves old text | Yes | Impossible by construction | One transaction per file, read-time check |

The old aligner's stores, largest first:

| Store | Why it is large |
|---|---|
| Keyword index (`bm25_index.db`) | One row per (term, chunk). Each row stores the term as text and the chunk id as text, and the chunk id is the absolute file path plus an index. The primary-key index stores both again. |
| Chroma write queue (`embeddings_queue`) | A log of every vector and its metadata as written. It is never purged. |
| Chroma HNSW vectors | float32 × 384 plus graph links. The int8 quantisation in `minilm_strategy.py` is converted back to float before storage, so it saves nothing. |
| Chroma metadata | Nine key/value rows per chunk, each with string keys, plus a trigram full-text table over empty documents. |
| Offset store | Path repeated per chunk, plus two indexes. |

The keyword index alone is most of the total. Deleting files does not shrink it.

Two further multipliers sit above the stores:

- **Chunk count.** Chunks are 800 characters, about 185 tokens, against a 512-token model limit. Every store scales with chunk count.
- **Junk.** Minified, vendored and generated files, binaries read as latin-1, and duplicate files are all indexed in full.

## 2. Design principles

1. **One store, one transaction per file.** A file's chunks, postings, vectors and metadata change together or not at all. Staleness between stores stops being possible.
2. **Integers inside, strings at the edge.** Files and chunks are integer ids. A path is stored once.
3. **Nothing in memory that grows with the corpus.** Indexes are on disk and memory-mapped; the process holds caches of bounded size.
4. **The index is derived data.** It carries a format version and a model identity, and can always be rebuilt from the files. A format change builds a new index beside the old one and swaps; there is no in-place migration code.
5. **Every file has a recorded outcome.** Indexed, skipped with a reason, or failed with a reason, visible to the owner.
6. **Refuse before guessing.** A retrieval that has nothing relevant says so. A spreadsheet question that cannot be parsed with confidence is not answered with `SELECT *`.
7. **Egress is declared.** Every frame that leaves the node unasked is listed in one contract, has an owner control, and is what the public claim is written from.
8. **No change ships without a number.** §4 comes first because nothing else can be judged without it.
9. **Size is a budget, not an outcome.** The index may use at most a quarter of the bytes of the files it covers, averaged over a node's corpus (§3.7). Every storage choice below is made against that budget and checked per commit.

## 3. The index store

### 3.1 Layout

One SQLite database per node in WAL mode (`index.db`), plus two fixed-width memory-mapped vector files. SQLite is already a dependency, is crash-safe, has a mature full-text engine, and can be encrypted as a whole (§10).

```text
files      (file_id INTEGER PK, source_id, rel_path, size, mtime_ns, content_hash,
            converter, converter_version, status, reason, level, indexed_at)
chunks     (chunk_id INTEGER PK, file_id, ordinal, char_start, char_end,
            unit_kind, unit_ref, level, text_hash, vector_slot)
chunk_text (text_hash PK, zstd BLOB)          -- converted documents only, see 3.4
lexical    FTS5 virtual table, contentless, rowid = chunk_id
term_band  (term_hash, band, df)              -- feeds the routing Bloom filter, §9
clusters   (band, cluster_id, n, sum BLOB)    -- running sums, feeds routing centroids, §9
meta       (format_version, model_id, model_rev, dim, quantisation, tokenizer_version, ...)

vectors.b1   one sign-bit code per slot    -- always present
vectors.i8   one reduced int8 vector per slot  -- optional rescoring tier, §3.3
```

`chunks` is stored compactly: integer columns only, with the hash truncated to 8 bytes. `sections` (§3.8) has the same shape for the coarse tier.

`unit_kind`/`unit_ref` carry structure: page 12, slide 4, sheet "Budget", heading path, symbol name. Results can then cite a page or slide instead of a line of converter output.

### 3.2 Keyword index

SQLite FTS5 in contentless mode (`content=''`, `contentless_delete=1`), with `rowid = chunk_id`, and without word positions (`detail=none`).

- Dropping positions is the largest single saving in the keyword index. The index records which chunks contain a term, not where.
- Phrase and proximity queries are answered in two steps: the index finds chunks containing all the words, and the phrase is verified against the chunk text when it is read. The candidate set is small, so this costs one read per candidate.
- Without positions FTS5 keeps no term counts and its own `bm25()` returns zero, so the index crate computes BM25 itself with each term counted once per chunk. Against exact counts this is better on some judged sets and worse on others, worst on financial question answering. Extra "frequency bucket" terms recover exact-count quality at extra index size. Decision 9 in §12.
- Postings are delta-compressed integer lists keyed by term, so the path-per-posting cost disappears.
- It is incremental. Adding or removing one chunk touches only that chunk's terms; there is no rebuild and no full rewrite on save.
- BM25 ranking runs in the index crate over the index's posting cursors, with the level filter applied before a chunk can enter the top results.
- The security level filter is a join on `chunks.level`, applied inside the query.

Tokenisation is one shared, versioned specification (§9.3) used by the node and by the cloud:

- Unicode normalisation and case folding.
- Identifier splitting: `getUserById` and `get_user_by_id` index both the whole token and the parts, so "get user by id" matches.
- Scripts without word spacing (Chinese, Japanese, Thai) are indexed as character bigrams. This replaces the current regex that turns a whole CJK sentence into one token. A one-character query word does not match a bigram-only index; whether single characters are indexed as well is decided in phase 1 from its size cost.
- The keyword index never tokenises for itself. It receives the terms this tokeniser produced, so the index and the Bloom filter cannot disagree, and it stores the tokeniser version in `meta` so a rule change triggers a rebuild.

The tokeniser is implemented in `node/crates/tokenizer` (version 2, which stopped treating numbers, dates, times and units as identifiers); its README states every rule and `tests/vectors.json` is the contract.

Findings from phase 1 that the design relies on:

- Without positions the keyword index meets its 0.15× gate on mixed corpora; prose alone, small indexes (where the term dictionary is a larger share) and Chinese and Japanese text (bigrams make the dictionary large) sit above it.
- Tantivy was evaluated as the alternative: faster queries, but a larger index and a second store outside the file's transaction, so SQLite stays. Deleting half the corpus returns the space after compaction.
- Offsets are byte offsets. A text file that is not UTF-8 is treated as a converted document and its text is stored.
- With deduplication, a vector slot belongs to a distinct text, not a chunk, so the phase 2 level mask needs the lowest level per slot.
- Under constant reads the write-ahead log grows without bound unless new reads are briefly held back; the store does this at most once a second.
- Idle and query memory stay flat as the index grows: they are bounded by fixed page-cache sizes.

### 3.3 Vector index

Each chunk stores one fixed-width record, written to a slot and reused after deletion, and optionally a second:

- **Sign-bit code**, always (`dim / 8` bytes: 48 at the current model).
- **A rescoring tier**, only if accuracy requires it. The planned 128-byte reduced vector is rejected (below).

Search is exact over the eligible set:

1. Scan the sign-bit codes for chunks at or below the caller's level. The question's vector is kept at full precision and scored against the bits (asymmetric scoring), which recovers part of what a bit-to-bit Hamming comparison loses at no storage cost.
2. If a rescoring tier is present, rescore the best few hundred with it.
3. Fuse with the keyword results (§7). The cloud reranker orders the final list.

The default is bit codes only.

Findings of phase 2 (dense search with `bge-small-en-v1.5` against float32 exact search, on public judged sets):

- Bit codes alone lose ranking quality when dense search is used on its own, so they miss a dense-only reading of the phase 2 gate.
- Reducing to 128 dimensions makes results worse than bit codes alone, with either a seeded projection or PCA. The model is not trained for truncation.
- The bit codes do find the right candidates: rescoring the best 200 at full dimension recovers nearly all of float32's top 10. What is lost is their order, which is the job of the keyword side and of the cloud reranker.
- Only a full-dimension tier (4-bit or int8 of all 384 dimensions) recovers float quality, and each such tier takes plain text above the 0.3× budget.

Fused with keywords in phase 3 (400-token chunks through the real pipeline, weighted fusion, no reranker), bit codes come close to fused float32, and the candidate set the reranker works from is nearly the same. Bit codes stay the default; the gate is rechecked with the reranker in the loop, and the 4-bit full-dimension tier remains the fallback (§3.9). Decision 6 in §12.

Why a flat scan and not HNSW:

- **Size.** No graph. At one million chunks the scan reads 48 MB, which a laptop core scans in tens of milliseconds.
- **Filtering.** Level filtering is a mask before the scan. Filtered search on a graph index degrades and is hard to make correct.
- **Updates.** Insert and delete are slot writes. There is no graph to repair and no rebuild.
- **Memory.** The files are memory-mapped; the OS pages them in and out.

A coarse partition layer (the `clusters` table already holds the centroids) is added only if phase 2 measures the flat scan above the latency budget at a size real nodes reach. The partitions and the routing centroids are then the same objects.

Accuracy risk: sign-bit codes lose more at 384 dimensions than at 768 or 1,024, where the published results are strongest. Asymmetric scoring, the keyword side and the reranker each absorb part of that; a full-dimension rescoring tier is the fallback. The gate is end-to-end recall against float32 exact search on the phase 0 corpus, with and without that tier.

### 3.4 Chunk text

Today chunk text is not stored; results are read from the live file at stored offsets. That keeps a second copy of the content off disk, and it is also the cause of the wrong-passage bug and of slow PDF re-conversions at query time.

- **Plain-text and code files:** keep reading from the file, but verify first. The `files` row holds size, mtime and content hash. If the file no longer matches, the result is dropped and the file is queued for re-indexing. A stale offset can no longer return text.
- **Converted documents (PDF, Office, EPUB and similar):** store the converted text once per file, zstd-compressed, keyed by hash. Expected cost is about a quarter of the extracted text. This is a second copy of content at rest and needs the encryption in §10. Decision 3 in §12.

### 3.5 Fewer, better chunks

- **Content addressing.** `text_hash` deduplicates identical chunks across duplicate files: one vector, one set of postings.
- **Structure-aware sizing.** Chunk on document structure first (section, slide, table, symbol), then pack to a token budget measured with the model's tokenizer, not a character count. The default budget rises from about 185 tokens to about 400, which halves every per-chunk cost. The exact figure is confirmed in phase 2.
- **Passage selection on read.** A larger chunk is less precise, so the node does not return it whole: when it reads the chunk text it returns the passage that best matches the question, with its position. This is the compression step of §7 made the normal path, with query terms always kept.
- **Admission control.** Size caps per file class, a real binary check, generated/minified/vendored detection, and `.gitignore` honoured inside repositories. What is refused is recorded in the ledger.

### 3.6 What is removed

`chromadb` (and its transitive dependencies), `rank-bm25`, the offset store, the two `file_state` stores, both `bm25_index.db` files, and the 64-entry file cache.

### 3.7 Size budget

The budget is index bytes divided by the bytes of the files covered, at most 0.25 averaged over a node's corpus. The index scales with extracted text, not file size, so the types differ widely. All figures are estimates until the phase gates measure them.

| File class | Text as a share of the file | Expected index, as a share of the file | Notes |
|---|---|---|---|
| PDF, Office documents, slides, EPUB | Usually a small fraction | Well under 0.25, including the compressed converted text of §3.4 | Easy case |
| Scans and images | None until OCR | Near zero without OCR; small with it | Ledger records "no text layer" |
| Plain text, Markdown, code | All of it | 0.15–0.3 | The hard case; breakdown below |
| CSV, TSV, JSON | All of it | To be measured; compressed columnar storage should meet it | §8.2 |
| xlsx, Parquet | Already compressed | A copy can exceed the file | Queried in place above a size threshold, §8.2 |

Plain text, per 1,000 bytes of text at a 400-token chunk (about 1,600 characters):

| Part | Bytes | Share |
|---|---|---|
| Sign-bit code, 48 bytes per chunk | about 30 | 0.03 |
| Keyword index without positions | 80–150 | 0.08–0.15 |
| Chunk and file rows | about 30 | 0.03 |
| Optional int8 tier at 128 dimensions | about 80 | 0.08 |
| **Total** | **140–290** | **0.15–0.3** |

The budget is enforced, not hoped for: the phase 0 harness reports the ratio per file class on every commit, and the node reports its own ratio in health so a regression in the field is visible.

### 3.8 Coarse tier for large and cold files

**Deferred (2026-11-20).** The 4-bit tier for queried files that SWA-26 built is a different thing: the hot tier, §3.9. Not built. With bit codes, plain text stays near the 0.3× bound at scale and small spreadsheets are re-read at query time, so a mixed node is expected under the budget without it, and the coarse tier would lower dense recall on exactly the files it covers while the 2% refusal condition (§12 item 11) is a gate. Very large files are handled by the per-class size caps at admission instead (logs 64 MiB, ledger `skipped`). It is revived only if mixed corpora turn out above 0.25×, or the reranker check (§12 item 6) requires the 4-bit tier everywhere. The design below stands for that case.

Some files cannot justify a fine-grained index: a multi-gigabyte log, an archive nobody has asked about in months. For these the node indexes sections of about 8–16 KB instead of chunks.

- **Stored:** one sign-bit code and one set of terms per section, about 0.05× of the text.
- **At query time:** the coarse index picks the best sections; the node reads them from disk, splits them into passages and scores the passages on the spot. Keyword scoring of a few hundred passages is cheap. Embedding is limited to the best 20 or so.
- **Cost:** one vector per section is blurry, so dense recall on specific facts is lower. The keyword side is barely affected.
- **Policy:** a file enters the coarse tier by size class at ingest, or by demotion when it has not contributed a result for a set period and the node is over its disk budget. A file that starts being cited is promoted. Both are background work under the governor, and both are ledger states.

The owner sets a disk budget for the index. The node meets it by demoting the coldest files first, and says so in the ledger.

### 3.9 Hot tier: 4-bit codes for queried files

Built in SWA-26 (index format 4) and wired into the node in SWA-49. `vectors.i4` holds a full-dimension 4-bit code per text, written only for files that queries return: promoted in the background by re-embedding, capped by `max_slots` and `max_file_slots`, least recently queried demoted first, idle files demoted on request. Rescoring uses a text's 4-bit code when present, else int8 or the sign-bit estimate.

The tier recovers most of the dense ranking quality that sign bits lose against float32. It costs nothing until a file is queried, then 192 B per text of that file.

**In the node (SWA-49, 2026-12-08).** The tier is off by default (decided 2026-12-08: the fused gain is too small for background re-embedding on every node, because the keyword lane already covers most of what the sign bits miss); `TIDANI_HOT_TIER=on` turns it on. It is revisited if the reranker shows a real end-to-end gain. After a search, the handler hands the files of its relevant hits to the ingestor (`Ingestor::note_queried`, `node/crates/aligner/src/hot.rs`). One governor job of class `Promote`, key `hot`, low priority, records the hits (`hot_note_queried`) and re-embeds the missing texts of each file that has none (`hot_missing`, chunk text read back through the node's source reader, 8 texts per model call) and stores their codes (`hot_promote`). It checks the governor between batches, so a pause, a slowdown or the time limit stops it, and it embeds with the governor's own embedder thread budget. The settle loop queues a `Demote` job at most every 6 hours that drops the codes of files not queried for 30 days (`IDLE_DEMOTE_SECS`). The dense lane re-ranks `2 x depth` candidates when the index has the tier.

Limits: `max_slots` 200,000 texts (192 B each, at most 38.4 MB; far more than the files a person asks about in a month, so it is a safety bound, not the working point); `max_file_slots` 2,000 texts (a larger file is never promoted: it would evict everything else). Past `max_slots` the least recently queried files are demoted first.

Finding that changed the design: the sign-bit estimate is not on the cosine scale. The 4-bit cosine of a promoted text sits well above its sign-bit estimate, so ranking promoted and unpromoted texts together by raw score pushed promoted texts above relevant unpromoted ones. `vector_search` now fits a least-squares line from the sign-bit estimate to the 4-bit cosine through the query's promoted candidates (at least 8; fewer: the list is ranked on the estimate alone) and maps the unpromoted candidates through it. The int8 tier is unaffected.

Costs: disk 192 B per promoted text (the file is preallocated at 192 B per slot, whether or not texts are promoted). In the node the re-embedding is the cost: the same model call as indexing, about one embed batch per 8 texts of a queried file, all under the governor's CPU budget.

## 4. Phase 0: measurement

Nothing recorded today measures accuracy: the harness calls endpoints that no longer exist, its numbers come from a previous embedding model, one metric exceeds 1.0, and there are no spreadsheet judgments.

- **Harness.** Language-neutral: it starts a node against a temporary home directory and drives it through the relay retrieval frames and the local API, the way the cloud and the app do. It can therefore score the Python aligner once, as the baseline, and the Rust aligner from its first commit. No model download in CI (a small fixed model is vendored for tests).
- **Corpus.** Versioned in the repository, with known answers. One slice per format, per vertical, and per condition: tables inside documents, speaker notes, scanned pages, non-English, non-UTF-8, exact identifiers, paraphrase with no keyword overlap, unanswerable questions, contradicting documents, cross-file questions. The review's 35-file corpus and 50 questions are the seed.
- **Metrics.** Rank-aware (recall@k, nDCG@10, MRR) per slice; refusal precision and recall on unanswerable questions; for spreadsheets, execution accuracy (the result set equals the expected one), never SQL shape.
- **Lifecycle tests.** Edit, atomic save, rename, move, delete while stopped, corrupt file: each asserts that a query afterwards returns current text or nothing.
- **Budgets tracked per commit.** Index bytes per source byte, idle memory, peak ingest memory, CPU-seconds per megabyte ingested, chunks per second on two pinned cores, query latency at 10k / 100k / 1M chunks.
- **Routing set.** Many simulated nodes with clearance bands, including exact-identifier and file-name questions, which the router lab of 2026-11-01 did not cover.

Gate: the harness runs in CI and reproduces the review's findings as failing tests.

## 5. Ingestion

### 5.1 Document model

Converters stop returning a string. They return elements: heading, paragraph, list, table, code block, slide, speaker notes, header/footer, footnote, page break, sheet. The chunker works on elements, so structure survives into `unit_kind`/`unit_ref`.

- **Tables inside documents** are emitted as row-preserving text chunks and, above a size threshold, also registered with the tabular vertical.
- **PDF:** layout-aware reading order for multi-column pages, table extraction, repeated header/footer suppression, page numbers kept.
- **pptx:** notes, tables, grouped shapes, chart text. **docx:** content controls, headers, footers, footnotes, comments, nested tables once.
- **HTML:** main-content extraction; scripts and styles dropped.

### 5.2 Format coverage

One registry in `shared/` maps extension and sniffed type to a converter; the node, the watcher, the docs and the desktop UI all read it, so they cannot disagree.

Added: `.doc`, `.ppt`, `.xls` (legacy binary formats), `.odt`, `.odp`, `.ods`, `.rtf`, `.eml`, `.msg`, `.mbox`, `.ipynb`, `.parquet`, and archives as containers of files. Unknown text-like files are still indexed as text, but through an explicit "generic text" converter that is recorded as such.

Image-only pages are detected and recorded as "no text layer". On-device OCR is a separate, optional background stage (decision 5 in §12): it is the single largest compute cost in this RFC and must run only under the governor in §5.5.

### 5.3 Ledger

The `files` table is the ledger. Every discovered file ends in one state: `indexed`, `skipped` (unsupported, too large, ignored, binary, no text layer, encrypted) or `failed` (with the converter error). The local API exposes counts and a pageable list; the desktop app shows "412 indexed, 9 skipped, 2 failed" with reasons.

### 5.4 Change detection

File-system events are advisory. They are lossy on every platform, and atomic saves arrive as renames.

- Handle created, modified, deleted and moved events, debounced per path.
- Treat every event as "re-examine this path": compare size, mtime and content hash with the ledger, then act.
- A reconciliation scan runs at start and periodically. It compares the directory listing with the ledger using size and mtime only, and converts a file only when those differ. This removes the full re-conversion on every start and catches whatever the watcher missed, including deletions while the node was stopped.
- A file's update is one transaction: delete old chunks, postings and vector slots; insert new ones; update the ledger row.

### 5.5 Resource governor

One component owns background work.

- A single bounded work queue; files are read, converted, chunked and embedded as a stream. No list of all file contents is ever held.
- Explicit thread budgets for ONNX Runtime and the worker pool, set from the core count with a low ceiling.
- Below-normal process priority for background work on every platform, restored for queries.
- Pause or slow down on battery, on high system load, and when the user is active. Policy is a setting with a sane default.
- Per-file memory ceilings: spreadsheets and CSVs are read in batches; oversized files are skipped with a ledger reason.

## 6. Embedding

### 6.1 Runtime

`onnxruntime` plus the `tokenizers` library, with pooling in numpy. `torch`, `sentence-transformers`, `transformers` and `optimum` leave the runtime; the ONNX export happens at build time and the model file ships with the release, so there is no first-run export. The model is quantised to int8 for inference. The CLI and the server use the same path.

### 6.2 Model choice

Constraints:

- **One embedding space per workspace.** Routing compares the question with node centroids, so every node and the cloud's query embedder must use the same model, revision, dimension and prefix convention.
- **The cloud must be able to serve it.** That limits the choice to what Workers AI or the planned self-hosted inference offers.
- **Laptop CPU budget.** Ingest throughput on two cores is a phase 0 budget.
- **Multilingual, and robust to quantisation.** Matryoshka-trained models allow truncating to 256 dimensions with little loss.

Candidates for the bake-off on the phase 0 corpus:

| Candidate | For | Against |
|---|---|---|
| `bge-small-en-v1.5` (current) | Small and fast; known quantity | English only; no Matryoshka training |
| `embeddinggemma-300m`, truncated to 256 | Multilingual; Matryoshka; already in the Workers AI catalogue | About ten times the parameters, so much slower ingest on CPU; the project moved off it once |
| A small multilingual model (for example `multilingual-e5-small`) | Multilingual at roughly the current cost | Needs self-hosted query embedding in the cloud |

Recommendation: keep `bge-small-en-v1.5` until the bake-off, because the store makes a model swap a background re-embed and not a redesign. If non-English accuracy is a product requirement, the realistic choice is between the last two rows, and it is a throughput-versus-hosting trade the numbers should make.

#### 6.2.1 Bake-off outcome (SWA-29, 2026-12-08)

Candidates: `bge-small-en-v1.5`, `bge-micro-v2`, `all-MiniLM-L6-v2` and `multilingual-e5-small`, all exported with `node/crates/embed/scripts/export_model.py` (int8 dynamic quantisation, per-channel), compared on throughput, memory and retrieval quality. `embeddinggemma-300m` could not be exported (gated repository); at 300M parameters it cannot meet the throughput goal on a CPU anyway.

What decided it:

- `bge-small-en-v1.5` ranks best on the larger public judged set, and int8 costs it little against fp32.
- `bge-micro-v2` and `all-MiniLM-L6-v2` are faster (MiniLM partly because it truncates at 256 tokens) but rank worse.
- `multilingual-e5-small` is slower, needs far more memory (a 250k-token vocabulary) and "query: " / "passage: " prefixes, and its concentrated embedding space breaks the sign-bit tier: it would need a re-centred or learned rotation.

Cloud query embedder. Constraint: the node and the cloud must embed in one space. Moving to any other model means serving it from the cloud's embedding endpoint and running the §6.3 model change protocol for every workspace.

Recommendation.
1. Keep bge-small-en-v1.5 int8 as the shipped model. It is the quality leader, and no other candidate reaches the throughput goal without a quality cost.
2. Fixing index time does not need a model change first: the cheaper levers are chunk-budget tuning (fewer tokens per chunk) and more threads. Pursue those under §3.5 first.
3. If throughput stays the blocker after that, bge-micro-v2 is the fallback candidate (same 384 dims and vector tiers, same pooling pipeline, quantisation-robust, half the size). Adopt it only through §6.3.
4. Multilingual: adopt a multilingual model only if non-English corpora become a requirement, chosen on a multilingual set, which this English-only bake-off cannot judge.

The cloud does not use Workers AI for question embeddings; it calls its configured `/embeddings` endpoint (`LLM_EMBED_MODEL`), so any of these models would need that endpoint to serve it, not a new service.

Not evaluated: embeddinggemma-300m (gated), multilingual retrieval quality, a chunk-budget sweep.

### 6.3 Model change protocol

`meta` records model id, revision, dimension and quantisation. A change builds new vector files in the background under the governor, serves from the old ones until complete, then swaps. The node advertises its model in `node_profile`; the router ignores profiles whose model does not match the workspace's.

## 7. Retrieval contract

- **One score.** Every hit carries a similarity in [0, 1], higher is better, with its provenance (dense, lexical, both). The distance/similarity mix-up cannot recur because distances never leave the store.
- **Fusion.** Dense and lexical are fused within a vertical. Across verticals, the node returns per-vertical lists with scores; the cloud reranker decides the interleave. Equal-weight rank fusion across verticals, which put a wrong spreadsheet answer level with the best text hit, is removed.
- **Relevance floor.** A calibrated threshold per vertical, fitted on the phase 0 unanswerable slice. Below it the node returns an explicit empty result with `reason: no_match`. *As built (2026-11-16, decision 11):* three states on the wire, `retrieve_response.match_state` = `match` | `weak` | `no_match` (optional; absent = unknown), and a per-result `metadata.match` (`match` | `weak`) on text, code and schema cards. `no_match` is an ok answer with no results; `weak` results go to the cloud reranker and are kept only above its own threshold (RFC 0001 §12 note).
- **Modes.** `keyword` runs FTS5 phrase and prefix queries. `broad` diversifies over fused candidates, lexical-only hits included.
- **Passage selection.** With larger chunks (§3.5) the node returns the best-matching passage of a chunk, with its position, and never drops sentences containing query terms. A request can ask for the whole chunk instead.
- **Probe mode.** Returns only the top fused scores and the count above the floor: no text, ids or names (RFC 0001 §10.2 tier 1). With this store a probe is one bit scan and one FTS lookup, so it is cheap enough to be a routing signal by default.
- **Results carry** the path relative to the source root, the unit reference (page, slide, sheet, symbol), and nothing else from metadata. *As built (2026-11-16):* `source` is `<root label>/<path under the root>`, the label being the shared folder's own name or `~` when that folder is the home directory or above it; `metadata.path` is the bare relative path. Local search on the device keeps absolute paths. The cloud cuts an absolute `source` from an older node to the same form (`swarm_contracts.retrieve.display_source`, vectors `sources.json`). Opening a cited file on the desktop is the local node's job: it resolves (`chunk_id`, `source`) against its own index; the cloud never holds the absolute path.

## 8. Verticals

### 8.1 Code

- Grammar loading through one language pack covering the common languages, with symbol extraction driven by each grammar's tag queries instead of hand-written node lists. This removes the TypeScript and C/C++ failures as a class.
- Chunks at method granularity with a token cap; oversized bodies are split on statement boundaries; module-level code is collected into remainder chunks so nothing is invisible.
- Parse trees with error nodes fall back for the affected region only.
- The `symbols` table is used at query time: an exact or prefix symbol match is a lexical hit with a boost.
- The import graph is either made correct per language (relative imports, re-exports) and exposed, or deleted. Recommendation: delete the ranking boost now and revisit when the eval shows a gap it would close.

### 8.2 Tabular

The natural-language-to-SQL parser cannot reach "any spreadsheet" by adding vocabulary. Direction (decision 4 in §12):

- **Primary path: validated SQL.** The node publishes a schema card per table on query: column names, types, value ranges, and a full distinct-value dictionary for low-cardinality columns. The cloud model writes SQL; the node validates and executes it with the existing sqlglot checks, which the review found sound.
- **Local parser:** kept only for a small set of intents it gets right, with a confidence threshold below which it refuses. No `SELECT *` fallback, no caching of unexecuted SQL, no learned alias store.
- **Results state their completeness:** row count returned and total, and whether a limit was applied.

> **Note (2026-11-15), as built in the cloud:** the validator is the node's own (the `tabular` crate: sqlparser plus DuckDB's parse, not sqlglot). The cloud flow is in RFC 0001 §12's note: cards from a `search` over `tabular`, one statement or a decline from the `sql` model, the statement run on the same node in `sql` mode under the same grant, one repair, at most two statements per node per question, warnings stated in the answer, "could not compute" instead of a guess. What a tabular chunk carries in `metadata` (`kind` `schema_card` / `sql_result` / `sql_error`, warnings, provenance, truncation, `error_kind`) is pinned in `swarm_contracts.tabular` with vectors; the frames themselves did not change.

Ingest is rebuilt on the document model's `sheet` element:

- Header detection with multi-row headers flattened into qualified names; blank rows no longer split tables; totals rows detected and excluded for every format.
- Type inference for currency, percent, locale decimal separators and day-first dates, decided per column, never per row.
- Encoding detection shared with the text path.
- Table identity is `(file_id, sheet, table)`, with a quoted, generated table name; the display name is separate. Name collisions and reserved words stop mattering.
- Ingest writes to a new table and swaps in one transaction, so queries never see a half-loaded table or a lock error.

Storage follows the size budget of §3.7:

- **Text formats (CSV, TSV, JSON):** stored once in compressed columnar form. The ratio to the source file is measured in phase 5; if it misses the budget, low-cardinality dictionary encoding and a sorted layout are the levers.
- **Already-compressed formats (xlsx, Parquet):** below a size threshold they are copied as today. Above it the node keeps only the schema card, per-column statistics and the distinct-value dictionaries, and loads the sheet on demand into a bounded cache. The first query on such a file is slower; the ledger marks it "queried in place". Parquet is read in place by DuckDB directly and needs no copy at all.
- The natural-language cache and alias store are removed, so they no longer grow.

## 9. Routing compatibility: centroids and Bloom filters

### 9.1 What the router needs from a node

| Signal | Answers | Built from |
|---|---|---|
| Centroids per clearance band | "Is this node about the topic of the question?" | `clusters` table |
| Term Bloom filter per band | "Does this node contain this rare word, identifier or name?" | `term_band` table |
| File-name Bloom filter per band | "Does this node hold a file called this?" | `files` table |
| Probe score | "How good is this node's best hit for this exact question?" | §7 probe mode |

Centroids generalise; Bloom filters are exact for the queries centroids are worst at. The router lab of 2026-11-01 rejected a sketch signal, but on topical public questions only; exact identifiers and names were not tested. Phase 0's routing set decides whether the Bloom lane earns its place, and the lab's finding that with few nodes only the probe routes nearly every question right still stands, which is why §7 makes the probe cheap.

### 9.2 Centroids from the index

Today the profile is built by sampling up to 20,000 chunk vectors and running k-means on a timer. Instead:

- Each chunk is assigned to a cluster in its band at insert time, and the cluster's running sum and count are updated in the same transaction. Deletes subtract. A centroid is `sum / n`, always current, at no sampling cost.
- Clusters split and merge on size thresholds during idle time.
- The number of clusters per band scales with the band's size, up to a cap in the contract. Only clusters with at least the minimum chunk count are exported.
- Exported as int8 with the cluster size, the model identity and a profile version. The existing "send only if it moved" rule is kept.
- A rule change that moves chunks between bands is an ordinary update of the affected chunks.

### 9.3 Bloom filters

- **Which terms.** Only discriminative ones: the tokeniser's classifier marks the term as identifier-like, and its document frequency on the node is below a threshold. The classifier is the first gate, because bigrams and short numeric parts are also infrequent and would otherwise fill the filter. Per-band counts are derived from the keyword index, which is updated in the file's transaction, and streamed straight into the filter; the index counts chunk changes since the last build so "rebuild when enough has changed" still works. Keeping exact counts in a separate table inside each transaction would cost more than the keyword index itself, because deletion needs each chunk's terms kept, so it was dropped.
- **Band boundaries move.** Bands are quantiles of the node's own levels (RFC 0001), so they shift as content changes. The relay crate owns re-banding: when the boundaries move it rebuilds the affected filters from the index, on the same schedule as the centroids.
- **Hashing.** Terms are HMAC'd before insertion. The key is derived from the workspace's routing key separately for each band and each filter type, so a term and a file name that happen to match do not set the same bits, and one band's filter says nothing about another's.
- **Supersedes RFC 0001 §10.2's lexical row** ("top-m BM25 terms in a 4,096-bit filter") in both term selection and sizing.
- **Sizing.** Sized from the term count for a 1% false-positive rate (about 10 bits per term), with a per-band cap in the contract. The fixed 4,096 bits in RFC 0001 holds only about 430 terms and is too small.
- **Shared tokeniser.** The filter only works if the cloud tokenises the question exactly as the node tokenised the text. The tokeniser of §3.2 is one Rust crate built natively for the node and to WebAssembly for the cloud (§14.1), checked against the same conformance vectors in both builds. Its version travels in the `node_profile` frame beside each filter, and the router ignores filters built with a version it does not run. A dependency upgrade that changes Unicode data counts as a version change.
- **Router use.** A gate lane, not another weight in the combiner: when a question contains identifier-like terms, nodes whose filter contains all of them are added to the route (capped), the same way `source_mentions` forces nodes today. Centroids and learned utility rank the rest.
- **Cloud side, as built (2026-11-19).** RouterDO runs the tokenizer's WebAssembly build (`cloud/packages/tokenizer`, the committed `.wasm` checked against the crate's sources, version and conformance vectors). Per question: `gate_terms`; for each eligible node, only filters in bands whose `hi` is at or below the asker's level on that node, under the current `key_id` and the tokenizer version the cloud runs; the filter key derived once per (key, kind, lo, hi) and kept in memory with the routing key. A node is added by the terms lane when every gate term is in one of its readable `terms` filters (they may sit in different readable bands, as the node-side simulation judges it), by the names lane when any gate term or name entry of a file name in the question is in a readable `names` filter. At most 4 added, best-scored first, on top of the budget. Centroids score a node by its best readable centroid. Filters are stored apart from the frames in RouterDO and read lazily. The lane's additions are kept apart in the evidence (`lane_evidence`) so its precision can be tracked.
- **Cloud against node (2026-11-20).** An offline harness dumped, per split, every node's `node_profile` v3 exactly as `Profile::profile` sends it under a test routing key, the key, and every question with its embedding, expected node, and the node-side gate terms, scores, lane matches and ranking, then ran the cloud code on it: each profile through the contract schema, the lane through the wasm tokenizer, `laneProbes` and `bloomLane`, the scores through `route`, and compared question by question. Node and cloud agree on every question: gate terms, lane matches, rankings with and without the lane, and scores up to f32/f64 rounding. A wrong routing key makes them disagree, so the check does see the keys.

### 9.4 Contract

`node_profile` gains a version field and carries: model identity; per band, its level bounds, centroids with sizes, the term filter and the file-name filter with their parameters and tokeniser version. Size is bounded by the caps. Unknown versions are ignored by the router, so nodes and cloud can be upgraded independently.

The security rules of RFC 0001 §10.4 apply unchanged: the router reads only bands at or below the asker's level on that node.

### 9.5 What this sends off the device

Centroids and Bloom filters are derived from content and leave before any query. Keyed hashing protects them from an outsider, not from whoever holds the routing key, who can test any word for membership per clearance band. RFC 0001 classed the Bloom filter as an opt-in tier for that reason. Decision 1 in §12.

## 10. Privacy and egress

- **Egress manifest.** One contract lists every unasked frame, its contents and its owner control. `docs/security.md` and the public wording are written from it. Owner controls for `node_profile` and `node_stats` are implemented, including the stats opt-out the contract already describes.
- **Results.** Relative paths, a relevance floor, per-request caps, and schema cards limited to tables the fused results touch.
- **File-name mentions** are resolved against files at or below the grant's level only, removing the existence oracle.
- **Log streaming.** Lines are structured; paths, SQL and query text are fields marked local-only and are never placed in the streamed buffer. Watching a node's log requires the owner's consent or a setting the owner controls.
- **At rest.** `index.db`, the vector files, the tabular database and the Drive cache are encrypted with a key held in the OS keystore. File permissions are tightened on all platforms.
- **Access log.** The node records every retrieval locally: grant id, level, verticals, result count.

## 11. Phases and gates

| Phase | Content | Gate |
|---|---|---|
| 0 | Measurement (§4) | Harness in CI; the review's findings reproduced as failing tests; budgets recorded |
| 1 | Index store (§3.1, 3.2, 3.4), ledger, transactional updates, reconciliation (§5.3, 5.4) | All lifecycle tests pass; keyword index at most 0.15× of plain text; phrase slice passes with read-time verification; no query stall after writes at 100k chunks |
| 2 | Embedding runtime, bit-code vectors, larger chunks with passage selection, governor (§3.3, 3.5, 5.5, 6.1) | End-to-end recall within 2 points of float32 exact search at the old chunk size, with the int8 tier on or off as measured; plain-text index at most 0.3× of the text; idle memory and ingest CPU budgets met on two pinned cores |
| 3 | Retrieval contract and probe mode (§7) | Refusal precision and recall targets on the unanswerable slice; keyword and broad slices pass |
| 4 | Document model and format coverage (§5.1, 5.2) | Per-format slices pass, including tables, notes and footers; every file in the corpus has a ledger state; corpus-average index at most 0.25× of the files |
| 5 | Code and tabular verticals (§8), in parallel with 4 | Per-language symbol slice passes; spreadsheet execution accuracy target met; zero unflagged wrong answers on the layout slice; tabular storage ratio measured and within budget |
| 5b | Coarse tier and disk budget (§3.8). **Deferred**, see §3.8 | Recall on the coarse slice within an agreed margin of the fine index; promotion and demotion pass the lifecycle tests; a node over its disk budget converges under it |
| 6 | Routing compatibility (§9) | Centroids match an offline recomputation; Bloom false-positive rate at target; routing set shows the gain over centroids alone |
| 7 | Egress hardening and documentation (§10) | Every claim in `docs/security.md` traced to a test |
| 8 | Model bake-off and chunk-budget tuning (§3.5, 6.2) | A measured recommendation; change applied through §6.3 |

Phases 1 to 3 are sequential. Phases 4 and 5 can run in parallel after 1. Phase 7's small items (relative paths, mention filter, log fields) should not wait for their slot.

## 12. Decisions needed

1. **Bloom filters by default, or opt-in?** They are content-derived data that leave before any query (§9.5). Recommendation: implement behind a per-workspace setting with the owner opt-out built at the same time, and decide the default from the phase 6 measurement. **Decided 2026-11-15: on by default**, with the owner opt-out built at the same time.
2. **Embedding model** after the phase 8 bake-off, including whether query embedding is self-hosted. **Decided 2026-12-08: bge-small-en-v1.5 int8** (§6.2.1). The cloud embeds questions through its configured OpenAI-compatible `/embeddings` endpoint (`LLM_EMBED_MODEL`), which must serve the same model; it is not Workers AI.
3. **Storing compressed converted text** for PDFs and Office files (§3.4). Recommendation: yes, with at-rest encryption; the alternative is re-conversion at query time. **Decided 2026-12-08: yes** (zstd 19, SWA-25).
4. **Spreadsheets through model-written SQL** (§8.2). Recommendation: yes. **Decided 2026-11-15: yes.** The cloud may be changed for it.
5. **On-device OCR.** Recommendation: record "no text layer" in phase 4, and add OCR as an opt-in background stage afterwards. **Decided 2026-12-08: deferred.** Files without a text layer are recorded as such; OCR is not built for now.
6. **Accuracy against size for vectors.** Bit codes alone keep the store near the plain-text budget but lose ranking quality in dense-only search; the 128-dimension tier is rejected; a 4-bit full-dimension tier recovers float32 quality at about 0.40× (§3.3). Fused with keywords, bit codes come close to float32 without a reranker (§3.3). Recommendation: ship bit codes only, recheck with the reranker, and add the 4-bit tier per node class only if the gap stays above 2 points. **Decided 2026-12-08:** bit codes stay the default; 4-bit codes only for files that queries return, through the hot tier (§3.9). 4-bit everywhere stays rejected: it takes plain text to about 0.4×.
7. **Large compressed spreadsheets queried in place** (§8.2), accepting a slower first query. Recommendation: yes, above a size threshold chosen in phase 5. **Decided 2026-12-08: yes.**
8. **Coarse-tier policy** (§3.8): the size class that starts coarse, the idle period before demotion, and the default disk budget. **Decided 2026-11-20:** the coarse tier is deferred (§3.8); these are set only if it is revived. The 4-bit tier for queried files is the hot tier (§3.9), not this coarse tier, which stays deferred.
9. **Term counts in the keyword index** (§3.2). Counting each term once per chunk keeps the keyword index within its budget; frequency buckets recover exact-count ranking at extra size, taking plain text above 0.3× with bit codes. Recommendation: decide at the phase 3 gate, where the keyword side is checked fused with vectors and reranked, since the other two may absorb the loss.
10. **Chinese, Japanese and similar text** indexes at about half its size, above the budget on its own. Recommendation: accept it for mixed corpora, where it adds almost nothing, and treat a mostly-CJK node as a coarse-tier candidate. **Decided 2026-12-08: English first.** Other languages are added later, one at a time; until then CJK is accepted as is.

11. **Who decides a question is unanswerable.** **Decided 2026-11-15:** the node refuses only what is clearly off topic and passes weak matches on, flagged, for the cloud reranker to judge. Accepted on the condition that the node refuses at most 2% of answerable questions, checked on held-out questions. Contract and cloud side (2026-11-16): `match_state` on `retrieve_response`, additive within v2; the cloud drops weak results whose rerank score is below `CONTEXT_WEAK_MIN_SCORE`, answers "not in your sources" without a model call when nothing else is left, and tells RouterDO which nodes said `no_match`. Spreadsheet SQL on a changed file is `error_kind: stale`, not `failed`.

## 13. Risks

- **Sign-bit recall at 384 dimensions** misses the target on its own in dense-only search (§3.3). The fallback is a 4-bit full-dimension tier, which moves plain text to about 0.40×, above the budget.
- **Larger chunks** may lower precision on short factual questions more than passage selection recovers. The fallback is a smaller budget for prose and the larger one for code and long documents, at a size cost.
- **FTS5 size, CJK bigrams and identifier splitting** may exceed the estimate; the phase 1 gate catches it before anything depends on it. Bigrams in particular enlarge the term dictionary.
- **A corpus of mostly plain text or code** will sit near 0.3×, above the average budget. Real prose with a large vocabulary sits above that, the keyword index being the largest part even without positions. With the coarse tier deferred (§3.8), such a node stays slightly over; term counts (decision 9) and the coarse tier are the levers if it matters.
- **A larger embedding model** may break the ingest budget on old laptops. The governor bounds the harm.
- **Legacy binary formats** each bring a parser of uneven quality; every converter is sandboxed by a timeout and a memory ceiling, and failures land in the ledger.
- **Small spreadsheets miss the size budget** if each is stored as its own DuckDB table, which has a large fixed cost; a large CSV is well within it. Small sheets are re-read at query time instead (tabular README).
- **Binary size.** DuckDB and ONNX Runtime are most of the node binary, so the node is closer to a hundred megabytes plus the model than "tens of megabytes".
- **DuckDB encryption uses its mbedtls fallback** (`force_mbedtls_unsafe`; DuckDB is not rebuilt against OpenSSL): accepted for now; the tabular store's AES-GCM then runs on DuckDB's slower, less-reviewed mbedtls path.
- **Scope.** This replaces most of the aligner's storage and ingestion. The phase gates are the protection against a long branch with no measurable progress.

## 14. Implementation language and layout

The aligner is rewritten in Rust. The plan above already replaces storage, ingestion and embedding, which is most of the Python code, and the product already ships a Rust binary on every node: `node-agent/` supervises the aligner and holds the device key.

### 14.1 Why

- **Footprint.** The Python build is a large binary with high idle memory. A Rust build is expected to be much smaller, with idle memory dominated by the model.
- **Concurrency.** Ingestion and queries run in parallel without an interpreter lock, and shared indexes cannot be mutated without synchronisation.
- **One tokeniser.** The tokeniser of §3.2 is a Rust crate compiled natively for the node and to WebAssembly for the Workers, so the node and the cloud cannot drift apart (§9.3). The TypeScript reimplementation and its conformance vectors are no longer needed.
- **Packaging.** One static binary per platform, built with the same toolchain as the node agent, including macOS and ARM.

Rust does not improve accuracy, embedding speed, index size or privacy; those come from the design in §3 to §10.

### 14.2 Workspace

A Cargo workspace at `node/` containing the existing agent and the new crates:

| Crate | Holds |
|---|---|
| `tokenizer` | Normalisation, identifier splitting, CJK bigrams, term hashing; native and WebAssembly targets |
| `index` | The store of §3: schema, transactions, keyword index, vector files, coarse tier, ledger |
| `embed` | ONNX Runtime session, model tokeniser, pooling, quantisation |
| `ingest` | Document model, chunker, reconciliation, watcher, governor |
| `convert` | Converters, run in a child process with a timeout and memory ceiling |
| `code` | Tree-sitter grammars, symbol extraction |
| `tabular` | Sheet normalisation, DuckDB storage, SQL validation, schema cards |
| `retrieve` | Fusion, relevance floor, passage selection, probe mode |
| `relay` | Relay client, grants, classification sync, profile and Bloom export |
| `aligner` | The binary: local API, wiring, CLI |
| `agent` | The existing `node-agent`, moved in unchanged |

The aligner stays a separate process from the agent, so the agent can lower its priority, restart it and survive its crashes.

### 14.3 Library choices

| Need | Choice | Note |
|---|---|---|
| Store | SQLite through `rusqlite`, bundled | FTS5 without positions; Tantivy is evaluated against it in phase 1, since it stores term counts without positions |
| Embedding | `ort` (ONNX Runtime) and `tokenizers` | Same runtime as today, without torch |
| PDF | A pdfium binding | Layout and table extraction on top |
| Office and OpenDocument | Zip plus a streaming XML parser, written here | Needed anyway for notes, footers and content controls |
| Spreadsheets | `calamine` for xlsx, xls and ods; DuckDB for CSV, JSON and Parquet | |
| SQL validation | `sqlparser`, plus DuckDB read-only with external access off | Same layered checks as today |
| Code | `tree-sitter` with per-language grammars and tag queries | |
| Watching | `notify` | Advisory only, §5.4 |
| Email | A mail-parsing crate for eml and mbox | msg and legacy doc/ppt are the weakest area; they land last |

### 14.4 What is ported, not redesigned

Grant verification, classification sync and retagging, clearance filtering and SQL access checks are security-critical and work today. They are ported behaviour-for-behaviour, with the existing Python tests translated first and used as the specification.

### 14.5 What is dropped

The Python aligner, its PyInstaller build, and the spaCy-based question parser. The local parser of §8.2 is rewritten as a small rule set or omitted, depending on decision 4.

### 14.6 Sequence

The phases of §11 stand. Phase 0 builds the harness and scores the Python aligner once as the reference. The Rust aligner is then built phase by phase against the same harness; the Python aligner is deleted when the Rust one passes phase 3, and the agent, the client's local-aligner calls and the relay frames switch in that same step.
