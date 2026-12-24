# ingest

Ingestion for the node (RFC 0002 §3.5, §5.1, §7): the document model, the
structure-first chunker, admission control and read-time passage selection.

**Not in this crate yet:** the watcher, the reconciliation driver,
converters (PDF, Office, HTML, legacy encodings) and the tree-sitter code
parser. The resource governor is the separate `governor` crate.

## Modules

| Module | What |
|---|---|
| `document` | Element stream (§5.1): heading (level, title span), paragraph, list (items), table (rows, header), code block (language), slide, speaker notes, header, footer, footnote, page break, sheet. Each element has its byte span and an optional `Unit` (page, slide, sheet, symbol). Parsers: plain text, Markdown (`pulldown-cmark`, GFM tables, footnotes, front matter), and a blank-line fallback for code. `Covering` enforces the stream contract on any parser, including future converters. |
| `chunker` | Packs elements into chunks of at most `budget` tokens (default 400) measured by a `TokenCounter`. Iterator API. |
| `tokens` | `TokenCounter` trait; `HeuristicCounter` (no model, for tests); `EmbedderCounter` for `embed::Embedder` behind the `embed` feature. |
| `admission` | §3.5 admission: vendored paths, `.gitignore`, class, size caps, generated files, content-based binary check, minified code. `Refusal::reason()` is the ledger's `skipped` reason. |
| `passage` | Best passage(s) of a chunk for a question, with byte positions; every question term present in the chunk kept; keyword-only or with a dense callback. |
| `segment` | Sentence and line segmentation shared by the chunker and passage selection. |
| `class` | `FileClass` by extension (stand-in for the §5.2 registry in `shared/`). |

## Public API

```rust
use ingest::{admission::Admission, chunker::*, document::{self, Format}, passage, tokens::*};

// Admission (outer Result: I/O error -> ledger `failed`; inner: decision).
let adm = Admission::default();                       // Caps::default() per class
match adm.check_file(root, rel)? {
    Ok(admitted) => { /* admitted.class, admitted.encoding */ }
    Err(refusal) => { /* tx.record_outcome(.., &refusal.outcome()) -> Skipped("ignored") etc. */ }
}

// Chunking.
let counter = EmbedderCounter::new(&embedder)?;      // feature "embed"
let chunker = Chunker::new(Budgets::default().config(class), &counter)?;  // refuses budget + reserve > model limit
for chunk in chunker.chunks(text, document::parse(text, &Format::for_path(rel))) {
    let chunk = chunk?;
    let spec = chunk.to_spec(text, level, band);      // index::ChunkSpec (byte offsets, unit_kind, unit_ref)
    let to_embed = chunker.embed_text(&chunk, text)?; // heading path + table header as context, then the chunk
}

// Passage selection on read.
let sel = passage::select(chunk_text, question, &passage::PassageOptions::default());
let sel = passage::select_dense(chunk_text, question, &opts, &query_vec, |texts| embed(texts))?;
// sel.passages: [Passage { start, end, score }] in chunk byte offsets; sel.whole
```

`Chunk`: `ordinal`, `start`, `end` (byte offsets into the text the index
reads), `tokens`, `unit`, `last_page`, `heading_path` (headings above the
chunk not inside it), `table_header`, `text_hash` (unkeyed BLAKE3-64; the
index keys its own), `forced_split`.

`unit_kind` values (`document::UnitKind`): 0 none, 1 page, 2 slide, 3 sheet,
4 symbol, 5 section (unit_ref = heading path `A > B`). The index crate does
not define these; it stores whatever `u8` it is given.

## Design decisions

- **Structure first, then tokens.** An element that fits is one piece. One
  that does not is split into rows (tables), items (lists), lines (code) or
  sentences, and only an atom that alone exceeds the budget is cut at token
  boundaries (word ends preferred); such chunks are `forced_split`. Pieces
  are packed greedily; on overflow the chunk is cut at the best-quality break
  that leaves it at least `min_fill` (0.5) full. Break quality: before a
  heading (higher level = better) > symbol change > page break > between
  elements > between rows/items/lines > between sentences > inside a
  sentence; directly after a heading is 0, so headings travel with their
  content. If the chunk would be under `min_fill` without the next element,
  that element is split to fill it, so small sections merge.
- **Slides and sheets are hard boundaries; pages and symbols are not.**
  Pages are layout accidents (a chunk spanning pages reports `3-4`); small
  symbols are packed, the chunk's `unit_ref` is its first symbol.
- **Tables of at least 3 rows get chunks of their own**
  (`own_chunk_table_rows`, 0 turns it off): the chunk before ends at the
  table, a heading directly before it stays with it, and the table's last
  chunk ends with it. Reason: a small table inside a long prose chunk ranks
  poorly in the dense lane for a question about the table, because the
  chunk's vector is mostly the prose. Cost: one more, smaller chunk per
  table.
- **Heading path is metadata, embedded as context, not stored twice.** The
  chunk text is read from the file at its span; the path is in `unit_ref`
  (kind `section`) and prepended for embedding only, within a 32-token
  `context_reserve` (outermost headings dropped first). A table's header row
  is prepended the same way for chunks that start inside a table. Reason: a
  chunk from the middle of "Install > Linux" often never says "Linux". The
  keyword index sees exactly the stored span, so a keyword hit still means
  the words are in the returned text. The retrieval effect of the embedded
  path has not been evaluated (see "Unverified").
- **No overlap.** At 400 tokens answers rarely fall across a chunk boundary,
  so overlap would only add tokens to embed and index.
- **Exact budget.** With a counter that is not declared additive at
  whitespace, each emitted chunk is recounted and shrunk until it fits. For
  bge-small-en-v1.5 the additive assumption held on every file tried, and it
  makes chunking noticeably faster; `EmbedderCounter` still defaults to recounting, because
  additivity is a property of the model's `tokenizer.json`, which the embed
  crate does not report. Opt in with `.assume_additive(true)` per model.
- **Budget ceiling.** `Chunker::new` refuses `budget + context_reserve >
  document_token_budget()` (510 for bge), so 500 needs `context_reserve` of
  at most 10.
- **Determinism.** No randomness, no hash-map iteration order in output;
  same text, elements, counter and configuration give the same chunks and
  hashes (tested).
- **Streaming.** Elements are parsed lazily, oversized elements are split
  lazily, chunks are yielded as soon as final. Exceptions: the whole text is
  in memory (the index's `prepare` takes `&str`; an mmap'd file works), and
  **Markdown is not streamed**: `pulldown-cmark` parses a document's block
  tree before yielding events, so its memory is proportional to the file.
  Admission caps Markdown at 16 MiB.
- **Admission.** `.gitignore` only inside a repository (a `.git` above the
  file), all levels plus `.git/info/exclude`, deepest wins; the global
  excludes file is not read. `vendor`/`third_party` count only inside a
  repository. Generated markers (`@generated`, `DO NOT EDIT`, ...) only for
  code and data, since prose may say "do not edit". Converter classes (PDF,
  Office) skip the binary check. Non-UTF-8 text is admitted as
  `TextEncoding::Legacy` for the generic text converter (not built). New
  ledger reasons beyond the index README's list: `generated`, `minified`,
  `vendored`.
- **Passage selection.** Units are sentences (lines for code and structured
  blocks); each window of consecutive units within `max_bytes` (600) is
  scored by summed weights of the question's content terms it holds (weight
  `ln(1 + units/units_with_term)`, x1.5 for identifier-like terms); the best
  is widened to `max_bytes`; each question term the window misses is added as
  the shortest unit holding it. The RFC's "never drops sentences containing
  query terms" is implemented as "every question term in the chunk occurs in
  the output", not "every such sentence", which would return most chunks
  whole. If a unit cut splits a term (a word over 300 bytes), the whole
  chunk is returned. Dense mode embeds up to 8 candidate windows (best
  keyword windows, then leading windows) and scores `cosine + 0.5 *
  keyword/best`.

## Tests (offline, no model)

```sh
cd node && cargo test -j 2 -p ingest
```

Span exactness on multi-byte UTF-8 and CRLF; determinism; table rows and
code lines never split; oversized elements split at sentences then tokens;
heading paths and headings never dangling; slides as hard boundaries and
page ranges; small sections merged; a property test (200 cases, random
mixes of prose, headings, lists, tables, fences, CJK, emoji, CRLF, form
feeds, long words) that no chunk exceeds the budget, chunks are disjoint and
cover every non-whitespace byte, recorded tokens equal an exact recount, and
output is deterministic, with an additive and a non-additive counter;
admission on a real tree (nested `.gitignore`, negation, `info/exclude`,
vendored, generated, binary in the head and in the middle, minified,
UTF-16, legacy encoding, caps); passage selection keeps every query term
present in the chunk (property test, 300 cases) and stays in bounds.

## Design notes

- **Chunk count.** At 400 tokens the chunker makes far fewer chunks than the
  old Python chunker (800 characters with 100 characters of overlap), which
  cuts every per-chunk cost. Forced splits are almost all in one-line JSON
  files, which go through the plain-text parser. The section `unit_ref` costs
  a few bytes per chunk.
- **Cost.** The model's tokenizer is nearly all the cost of chunking, and
  chunking is far faster than embedding the same text. Plain-text chunking
  memory is constant beyond the file itself; Markdown's is proportional to
  the file (`pulldown-cmark`'s block tree).
- **Passage selection.** Keyword-only selection keeps the answer in most
  passages; the misses are paraphrases, whose questions share no content
  word with the text, and dense rescoring recovers most of them.

`cargo build --release -p ingest --features bench` builds `ingest-bench`
(`chunk-stats`, `throughput`, `passage-eval`), the tool behind these notes.

## Unverified / not done

- Retrieval effect of embedding the heading path (and of 400 vs 185-token
  chunks): needs the full pipeline (index + embed + harness adapter), not
  built here.
- Passage selection was checked on small files; on chunks that are mostly
  full, keyword-only selection may do differently.
- Markdown parsing memory is proportional to the file (above).
- Plain-text heuristics (ALL-CAPS and numbered headings, tab/pipe tables)
  are untested against real-world text beyond the unit tests.
- Code: no symbols until the `code` crate; `document::code` documents the
  seam (one `CodeBlock` per symbol with `Unit::Symbol`).
- Admission does not read the global git excludes file and does not expand
  archives; legacy encodings and UTF-16 are admitted but nothing decodes
  them yet.
