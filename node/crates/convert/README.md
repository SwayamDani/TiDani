# convert

File converters for the Rust node (RFC 0002 §5.1–5.3, §13, §14.2): a format
registry, converters that turn a file into converted text plus an element
stream, typed outcomes that map onto the ledger, and a worker process that
runs a conversion under a wall-clock timeout and a heap ceiling.

```rust
// In-process (tests, CLI, trusted small files):
let mut out = convert::Collected::default();
let outcome = convert::convert_file(path, &convert::Options::default(), &mut out);

// Isolated (how the node should run it):
let cmd = convert::isolate::WorkerCommand { program: node_exe, args: vec!["convert-worker".into()], env: vec![] };
let outcome = convert::isolate::convert_isolated(&cmd, path, &opts, &convert::isolate::Limits::default(), &mut sink);
```

`convert-worker` (this crate's binary) is the worker used by the tests and a
small CLI: `convert-worker convert FILE... [--elements] [--text]`,
`convert-worker isolated FILE...`, `convert-worker registry` (the registry as
JSON for the desktop UI and the docs).

## What a conversion produces

A [`Sink`](src/emit.rs) receives the converted text in pieces and elements
whose byte spans point into it, in order, then the [`Outcome`](src/outcome.rs):

| Outcome | Ledger | Reasons |
|---|---|---|
| `Converted { format, converter, conversion }` | `indexed` | `conversion` carries text and element counts, `text_is_source` (UTF-8 text and Markdown: spans are file offsets, §3.4), the encoding and its confidence, pages / slides / sheets, pages without a text layer, warnings |
| `Skipped { reason, detail }` | `skipped` | `unsupported`, `encrypted`, `no_text_layer`, `too_large`, `binary` |
| `Failed { kind, error }` | `failed` | `malformed`, `io`, `panic`, `timeout`, `memory_ceiling`, `crashed`, `protocol` |

Low-confidence text decoding is not a skip: the text is converted and the
outcome carries `encoding.confidence = low` plus a warning, so the owner sees
it. Empty files convert to nothing. A sink may have received text before a
`Skipped` or `Failed` outcome; callers discard it (the index writes a file in
one transaction).

## Registry

[`src/registry.rs`](src/registry.rs) is the one table (`FORMATS`,
`CONVERTERS`); `export_json()` is what the UI and docs read. Each format has
a `class` equal to `ingest::class::FileClass` so that module can read the
table at merge instead of its own lists.

Detection ([`src/sniff.rs`](src/sniff.rs)): content wins for magic-numbered
and container formats (`%PDF-`, zip with `word/document.xml`,
`ppt/presentation.xml`, `xl/workbook.xml`, an ODF/EPUB `mimetype` member; OLE
compound files by stream name: `WordDocument`, `Workbook`, `PowerPoint
Document`, `__substg1.0_*`, and `EncryptionInfo` + `EncryptedPackage` for
encrypted OOXML; `{\rtf`; image, archive and executable magic). Among text
formats the extension wins. Text with no known extension is sniffed for
HTML, notebooks, mbox and e-mail, else goes to `generic_text`, which the
outcome records ("unknown format: indexed as generic text"). Disagreements
(a `.doc` that is RTF, an `.xls` that is HTML) are converted by content and
noted in the warnings.

| Format | Extensions | Converter | Library | Licence | Extracted | Known gaps |
|---|---|---|---|---|---|---|
| Plain text, code, data, logs | .txt .rst .tex …, code, .json .yaml …, .log | `text` | encoding_rs 0.8, chardetng 1.0 | (Apache-2.0 OR MIT) AND BSD-3-Clause; Apache-2.0 OR MIT | Decoded text verbatim with encoding and confidence; paragraphs at blank lines (code blocks for code); form feeds as pages | Finer structure is `ingest::document::text`'s job; BOM-less UTF-16 of a non-Latin script is not recognised |
| Markdown | .md .markdown … | `markdown` | pulldown-cmark 0.13 | MIT | Headings (title range), paragraphs, lists (items as parts), GFM tables (rows, header), fenced code with language, footnotes, front matter; spans into the file | Nested lists are one top-level item |
| CSV / TSV | .csv .tsv .tab | `delimited` | csv 1.4 | Unlicense OR MIT | Table elements of 200 rows, header row marked, delimiter by extension or sniffed | Text search only (querying is `tabular`'s) |
| HTML | .html .htm .xhtml | `html` | html5ever 0.40 + markup5ever_rcdom 0.40 | MIT OR Apache-2.0 | Main content (main / article / body minus chrome); headings, paragraphs, lists, tables (nested tables' rows not mixed in), pre; scripts, styles, nav, aside, forms, hidden dropped; BOM / meta charset / detection | No text-density scoring; CSS-hidden text other than inline `display:none` kept; tree building is quadratic in nesting depth (contained by the timeout) |
| PDF | .pdf | `pdf` | pdf-extract 0.12 over lopdf 0.42 | MIT, MIT | Text layer per page (`Unit::Page`), reading order by XY cut (two-column pages column by column), headings by type size, gap-separated multi-cell lines as tables, repeated margin lines kept once as header/footer, image-only pages reported, all-image PDFs skipped as no text layer, empty-user-password encryption opened | Ruled tables without gaps, merged cells, rotated text; fonts pdf-extract cannot map; no OCR; tested only on reportlab and hand-written PDFs |
| Word | .docx .docm .dotx | `docx` | zip 9 + quick-xml 0.42 (own walker) | MIT, MIT | Headings by style name / outline level, lists, tables (rows as parts; a nested table once, inside its cell), content controls, custom XML, text boxes once (`mc:Choice`, not the VML fallback), tracked insertions, headers and footers per type (each distinct text once), footnotes, endnotes, comments with author | Field results only; SmartArt, charts and embedded objects not read |
| PowerPoint | .pptx .pptm .potx .ppsx | `pptx` | zip 9 + quick-xml 0.42 | MIT, MIT | Slides in presentation order (`Unit::Slide`), title as heading, text frames, grouped shapes, tables, chart title / series / categories, speaker notes, comments | SmartArt, embedded objects, chart values |
| Spreadsheets | .xlsx .xlsm .xlsb .xls .ods | `spreadsheet` | calamine 0.38 | MIT | Sheet markers (`Unit::Sheet`) and table elements of non-empty rows, dates formatted | Text search only; formulas, merged spans, charts |
| OpenDocument text | .odt .ott | `odt` | zip 9 + quick-xml 0.42 | MIT, MIT | Headings with levels, paragraphs, lists, tables (header rows), text boxes, footnotes / endnotes, annotations, master-page headers and footers; manifest encryption detected | Embedded objects |
| OpenDocument presentation | .odp .otp | `odp` | zip 9 + quick-xml 0.42 | MIT, MIT | Slides, titles, text boxes, shapes, tables, speaker notes | Charts, embedded objects |
| RTF | .rtf | `rtf` | own parser + encoding_rs | (own code); see encoding_rs | Paragraphs, tables, headers, footers, footnotes, annotations; `\ansicpg`, `\'hh`, `\u`; field results; tracked deletions, font tables, pictures, unknown `\*` destinations dropped | `\fcharset` per font not applied; shape text boxes dropped; no heading levels |
| EPUB | .epub | `epub` | zip 9 + quick-xml 0.42 + HTML | MIT | Spine order through the HTML converter, nav document skipped, percent-encoded hrefs; DRM detected (font obfuscation is not DRM) | Fixed-layout image books have no text |
| E-mail | .eml | `email` | mail-parser 0.11 | Apache-2.0 OR MIT | Subject heading, From/To/Cc/Date paragraph (`headers` label), text bodies (HTML only when there is no text part), attached messages recursively, attachment names | Attachments listed, not converted; S/MIME / PGP bodies reported, not read |
| Mailbox | .mbox | `mbox` | mail-parser 0.11 | Apache-2.0 OR MIT | Each message as above | As e-mail |
| Outlook message | .msg | `msg` | cfb 0.16, chrono 0.4 | MIT; MIT OR Apache-2.0 | Subject, sender, To/Cc, submit time, plain or HTML body, attachment names | Compressed-RTF-only bodies; attachments; **synthetic fixtures only** |
| Notebook | .ipynb | `ipynb` | serde_json 1 | MIT OR Apache-2.0 | Markdown cells by the Markdown rules, code cells with the kernel language, text outputs (`output` label) | Rich outputs |
| Word 97-2003 | .doc .dot | `doc` | cfb 0.16 + own piece-table reader | MIT | Piece-table text (8-bit and UTF-16), paragraphs, table rows, text boxes, headers / footers (PlcfHdd), footnotes, endnotes, comments, field results; tracked deletions dropped (sprmCFRMarkDel) | No headings or lists (styles not read); a multi-paragraph first cell splits; Word 6/95 `unsupported`; encrypted `encrypted` |
| PowerPoint 97-2003 | .ppt .pps .pot | `ppt` | cfb 0.16 + own record walker | MIT | Slides in list order, placeholder text (title as heading), drawing text boxes via the persist directory, notes matched by slide id | Tables as one paragraph per cell; charts; encrypted `encrypted` |
| Images | .png .jpg .gif .tif .webp .heic … | `image` | — | — | Nothing: `skipped: no_text_layer` for the OCR stage | No OCR (decision 5) |
| Archives, Parquet | .zip .tar .gz .7z …, .parquet | `none` | — | — | Nothing: `skipped: unsupported` | Archives not expanded; Parquet is `tabular`'s |
| Unknown text | anything that sniffs as text | `generic_text` | as text | as text | As text, recorded as generic | — |

Executables and other binaries are `skipped: binary`; unknown OLE files
`skipped: unsupported`.

### Why these libraries

All dependencies, transitive included, are MIT, Apache-2.0, BSD, ISC, Zlib,
Unlicense, CC0/MIT-0 or Unicode-3.0 (checked with `cargo tree -f "{l}"`); no
GPL, LGPL, AGPL or MPL. scraper was tried first and dropped because its CSS
selector dependencies (`selectors`, `cssparser`) are MPL-2.0.

- **PDF: pdf-extract over lopdf, not pdfium.** The RFC (§14.3) names a pdfium
  binding. pdfium is a C++ shared library that has to be downloaded and shipped
  per platform and cannot be built from crates.io offline; pdf-extract is pure
  Rust, handles fonts, encodings and ToUnicode maps, and reports each glyph's
  position, which is all the layout analysis here needs. Its weakness is
  robustness on malformed files (it unwraps), which the per-page
  `catch_unwind` and the worker process contain. If real-world quality falls
  short in the phase gate, `pdfium-render` (MIT/Apache, loads pdfium at run
  time) can replace the glyph source behind the same `Collector` without
  touching the layout code.
- **Office and OpenDocument: zip + quick-xml with walkers written here**, as
  the RFC says: notes, footers, content controls, text boxes and tracked
  changes need control no extraction crate gives. The XML is parsed into a
  small owned tree with a nesting cap (400) so the recursive walkers cannot
  overflow the stack.
- **Spreadsheets: calamine** (RFC choice) for xlsx, xlsb, xls and ods.
- **Legacy doc / ppt / msg: cfb plus readers written here** against
  [MS-DOC], [MS-PPT] and [MS-OXMSG]. No pure-Rust crate reads them; the
  parts implemented are the documented, stable structures (piece table, FIB
  counts, PlcfHdd, CHPX FKPs; record headers, slide lists, persist directory;
  property streams). Word 6/95 is refused rather than guessed.
- **Text: encoding_rs and chardetng** (Firefox's decoder and detector).
  chardetng gives no confidence, so [`src/textenc.rs`](src/textenc.rs) adds
  one: the guess is re-run under regional hints and compared with other
  legacy decodings by a plausibility score (control and replacement
  characters, symbols glued to letters, mixed scripts and case flips within
  a word, a double-byte character glued to lower-case Latin). Replacement
  characters or a clearly more plausible rival make it `low`.
- **Mail: mail-parser** (Stalwart; MIME, charsets, transfer encodings, mbox).
- **RTF: written here.** The RTF crates on crates.io do not split headers,
  footers, footnotes and annotations or handle `\uc` skipping and code pages
  together.

## Isolation (§13, §14.2)

```
parent (node)                              worker (node binary, worker mode)
  spawn, stdin <- Request JSON  ---------->  set heap ceiling, open file
  frame reader  <-- T text piece (<=1 MiB) - converter writes as it goes
                <-- E element JSON
                <-- O outcome JSON (last)
  watchdog thread: try_wait every 10 ms; kill at deadline
  stderr thread: keeps the last 8-16 KiB
```

- **Protocol** ([`src/worker.rs`](src/worker.rs)): one JSON request on stdin
  (path, options, heap ceiling); frames `tag u8 | len u32 LE | payload` on
  stdout. Text arrives in pieces of at most 1 MiB; neither side holds a
  file's whole text unless its sink does. The parent rejects frames over
  16 MiB, text that is not UTF-8, unknown tags, and elements whose spans run
  past the text received or go backwards, and kills the worker.
- **Timeout** ([`src/isolate.rs`](src/isolate.rs)): a watchdog thread owns
  the child, polls `try_wait`, and at the deadline calls `Child::kill`
  (SIGKILL on Unix, `TerminateProcess` on Windows) and reaps it; the closed
  pipe ends the frame reader. Result: `failed: timeout`.
- **Heap ceiling** ([`src/alloc.rs`](src/alloc.rs)): the worker binary
  installs `convert::alloc::Limited` as its global allocator. Over the
  ceiling an allocation returns null: fallible allocations (such as
  `fs::read`'s up-front reserve) fail cleanly and become `memory_ceiling`
  in the worker; infallible ones trigger Rust's allocation-error abort, whose
  `memory allocation of N bytes failed` line the parent finds on stderr and
  records as `memory_ceiling`. Portable by construction (no `RLIMIT_AS`,
  which macOS does not enforce, no job objects). It counts heap only. This
  is the crate's only `unsafe` (a `GlobalAlloc` impl forwarding to `System`).
- **Crashes**: no outcome frame plus an abnormal exit is `crashed` with the
  status and the stderr tail. Converter panics never get that far: the
  worker catches them (`failed: panic`), and PDF pages are extracted one by
  one under `catch_unwind` so a panicking page costs only that page.
- **Wiring into the node binary**: install the allocator
  (`#[global_allocator] static A: convert::alloc::Limited = Limited::new();`)
  in the aligner binary, add a worker mode that calls
  `convert::worker::run(stdin, stdout, &|m| A.set_limit(m))`, and point
  `WorkerCommand` at the binary itself. The allocator costs one relaxed
  atomic add per allocation in the main process too. Priority lowering and
  the worker pool belong to the governor (§5.5), not here.

## Element model and `ingest::document`

[`src/document.rs`](src/document.rs) mirrors `ingest::document` on
`node-chunker` (as committed there): `UnitKind`, `Unit`, `ElementKind`,
`Element` with the same names, variants, fields and methods. Differences,
all additive:

1. Every type derives `serde::{Serialize, Deserialize}` (elements cross the
   process boundary); `Unit::Sheet`'s `Arc<str>` needs serde's `rc` feature.
2. `ElementKind::Comment` is new (docx, odt, rtf, doc and pptx comments).
3. `Element::label: Option<Arc<str>>` is new: header/footer type
   (`default`, `first`, `even`), comment author, sheet name on a sheet's
   tables, `chart`, `headers` (e-mail), `output` (notebook). `Element::new`
   sets it to `None`; the chunker can ignore it.
4. `ElementKind::name()` is new (lower-case kind name for logs and tests).
5. Not mirrored: `Format`, `parse`, `Covering` and the text / Markdown /
   code parsers, which are ingest's. Streams here satisfy `Covering`'s
   contract (spans in order, on character boundaries, non-empty unless a
   marker, parts inside the element) and the tests check it; running them
   through `Covering` at merge is still advisable.

Conventions: page and slide markers are emitted before each page or slide
(including the first) and every following element carries the unit; headers
and footers kept once carry no unit; table cells are joined with `" | "`,
one row per line and one part per row.

## Tests

`cargo test -p convert` (offline):

- [`tests/formats.rs`](tests/formats.rs): fixtures from
  [`tests/fixtures/make_fixtures.py`](tests/fixtures/make_fixtures.py)
  (python-docx, python-pptx, openpyxl, reportlab, pypdf, msoffcrypto-tool,
  and LibreOffice for doc, ppt, xls, odt, odp, ods, rtf; `rich.ppt` is
  committed gzipped). Every fact is a `FACT-` token checked for presence,
  count (nested table, text box once, no deleted text) and place (element
  kind, slide, page, sheet, label). Also: the eval corpus's six non-UTF-8
  files rebuilt byte for byte and decoded exactly with at least medium
  confidence; noise flagged low; HTML main content; EPUB spine and DRM;
  synthetic `.msg`; zip bomb, text and file caps; encrypted docx, PDF (user
  password) and ODT (manifest).
- [`tests/isolation.rs`](tests/isolation.rs): isolated results equal
  in-process ones; a 3 MB text streams in pieces; timeout kills a stalled
  worker within the deadline; the heap ceiling stops both a too-large read
  and a later infallible allocation; abort, garbage frames and an element
  past the text; a refusing sink; deep nesting (HTML, RTF, XML); and 105
  truncated or byte-flipped copies of 15 fixtures, each ending in an outcome
  through the worker (never `protocol` or `timeout`) and agreeing with
  in-process conversion.
- Against the generated test corpus, by hand with
  `convert-worker isolated`: every file ends in an outcome (scans
  `skipped: no_text_layer`), and speaker notes, the docx header and footer,
  the PDF catalogue footer (kept once), all six encodings including UTF-16,
  and both `.odt` files come out as expected. This run is not an automated
  test here.

## Not done, or not verified

- **macOS and Windows are untested**: kill-on-timeout uses `Child::kill`
  and the allocator is portable code, but neither has been built or run on
  those platforms.
- PDF quality on real-world files (CID fonts, broken cross-reference
  tables, scanned-with-OCR-layer PDFs) is unverified; table detection is
  heuristic and was only tested on synthetic layouts. No pdfium path.
- `.msg` is tested only on synthetic compound files; `.doc` and `.ppt` only
  on LibreOffice output, not Microsoft Office output; `.xlsb`, encrypted
  `.xls` / `.ppt` / `.doc` and real encrypted ODF files are untested
  (detection code exists for each); the encrypted-zip-member path is
  untested.
- BOM-less UTF-16 in a non-Latin script is not detected (it has few NUL
  bytes); such a file is decoded as something else with low confidence or
  refused as binary.
- Archives are not expanded; Parquet is left to `tabular`; no OCR.
- HTML tree building is quadratic in nesting depth; very deep files end in
  `timeout`.
- Not wired into a node binary yet (there is none on this branch); the
  watcher, ledger writes and governor are other crates' work.
