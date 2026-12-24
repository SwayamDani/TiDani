# code

Tree-sitter symbol extraction and code chunking for the node (RFC 0002
§8.1, phase 5). One parse of a file gives its symbols, the names it defines
(for exact-identifier lookup) and chunks that tile the file within a token
budget.

```rust
use code::{analyze, Options};
let file = analyze(path, &text, &counter, &Options::default())?;
file.status          // Parsed | ParsedWithErrors | Fallback(reason)
file.symbols         // name, kind, qualified_name, span, lines, signature, doc
file.defined_names   // distinct simple names, source order
file.chunks          // span, tokens, unit_kind, unit_ref, context, symbols
```

## Public API

| Item | Purpose |
|---|---|
| `analyze(path, text, &dyn TokenCounter, &Options) -> Result<CodeFile>` | Detect the language, parse once, extract, chunk |
| `analyze_as(Language, ...)` | Same for a known language |
| `extract_symbols(Language, text, &Limits)` | Symbols without chunking |
| `chunk_lines(text, counter, budget)` | Line-based chunks for any text |
| `detect(path, text) -> Option<Language>` | File name, extension (`.h` sniffed for C++), shebang |
| `detect_generated(text) -> GeneratedHint` | Generated/minified signals, no refusal |
| `TokenCounter` | `count(&str) -> Result<usize, TokenError>`, `max_tokens()` |
| `ApproxCounter` | Model-free counter for tests and estimates only |
| `Options { budget_tokens (400), limits }`, `Limits { max_file_bytes (2 MiB), parse_timeout (2 s) }` | Guard rails |

`TokenCounter` mirrors `ingest::TokenCounter` (`count`, `max_tokens`); the
`token_spans` and `additive_at_whitespace` methods are not needed here because
oversized text is cut by asking for counts. Joining the crates takes an
adapter that maps `ingest`'s error into `TokenError`.

## Chunk contract (what `index` needs)

* `span` is a **byte** range into the file text; chunks are contiguous, start
  at 0, end at `text.len()`, so `text[span]` over all chunks is the file.
* `unit_kind` is the symbol kind (`function`, `method`, `class`, ...) when the
  chunk is one symbol or a symbol with its members, `symbols` for several
  unrelated ones, `remainder` for code outside any symbol, `lines` for the
  fallback. `unit_ref` is the qualified name (`Server.Start`) of the first
  symbol.
* `context` is one line (`method Ledger.reconcile: public int reconcile(...)`)
  that names the enclosing or split symbol. It is not part of the span, so the
  index stores `text[span]` and the embedder is fed `chunk.embed_text(text)`.
  The token budget counts that text, context included.

## Design

1. **Units.** Top-level symbols (with their leading comment, attributes,
   decorators and `export`, to the end of their last line) and the code between
   them (imports, top-level statements) tile the file.
2. **Fit or open or cut.** A unit within the budget is one piece. An oversized
   container (class, impl, module) is opened: its header, members and the code
   between members become pieces whose context is the container's signature.
   Any other oversized unit is cut at the shallowest syntax boundaries (lines
   where a syntax node starts the line) that make the parts fit, deeper ones
   for a part that still does not, then at line boundaries, and only for a
   single line over the budget at character boundaries (`forced_split`).
3. **Pack.** Neighbouring pieces with compatible context are merged while the
   exact token count stays within the budget. Counts are always exact (no
   additivity assumed); every chunk is re-measured before it is returned.

Determinism: no hashing or threading is involved; the same input, counter and
options give the same chunks.

Symbols come from tree-sitter queries in `queries/<language>.scm` (captures
`@def.<kind>`, `@name`, `@scope`; the later pattern wins when several match
one node; conventions are in `src/symbols.rs`). Qualified names use `.`
through enclosing containers; Go methods are qualified by their receiver type,
C++ `a::B::f` by its written scope. Locals (anything inside a function body)
are not symbols.

### Parse failure and guard rails

* Unknown language, grammar not compiled in, file over `max_file_bytes`, parse
  over `parse_timeout`, or no tree: the file is split by lines and
  `Status::Fallback(reason)` says why. There are no symbols.
* A tree with error nodes is `ParsedWithErrors`. Symbols are still taken from
  the valid parts; a symbol or gap that has an error inside is cut at lines
  only (never at syntax boundaries). Tree-sitter's recovery can swallow the
  rest of a file into one error (an unclosed bracket); the file still tiles,
  but later symbols are then not found.
* `detect_generated` reports `@generated` / `DO NOT EDIT` style markers in the
  first 20 lines and minified shape (mean line over 200 bytes or a line over
  5,000 bytes in a file of at least 1 KiB). Admission control stays in `ingest`.

## Why Go, Rust and Ruby needed fixing

The Python code pipeline (`aligner/src/pipelines/code/ast_chunker.py`) maps
only `.py .js .ts .tsx .java .cpp .c .h` to a grammar, and
`aligner/pyproject.toml` installs only the python, javascript, typescript, java
and cpp grammars. `.go` is in the text pipeline's list, so Go files were
chunked as prose with no symbols; `.rs` and `.rb` were in neither list and were
not indexed at all (REPORT.md: ".odt, .rb ... produce no chunks"; ".go and .rs
go to the text pipeline"). Two further defects in the old map, fixed here:
`.tsx` was parsed with the TypeScript grammar (which cannot parse JSX; it has
its own grammar) and `.c` was parsed as C++. This crate has a grammar and a
query for each of those languages and tests Go, Rust and Ruby
shapes (`tests/chunking.rs`).

## Languages

| Language | Extensions / names / shebang | Grammar crate (version) | Kinds extracted |
|---|---|---|---|
| Python | py pyi pyw, `python` | tree-sitter-python 0.25 | function method class const (UPPER_CASE) |
| JavaScript | js mjs cjs jsx, `node` | tree-sitter-javascript 0.25 | function method class const |
| TypeScript | ts mts cts | tree-sitter-typescript 0.23 | + interface type enum module |
| TSX | tsx | tree-sitter-typescript 0.23 (TSX grammar) | same |
| Go | go | tree-sitter-go 0.25 | function method (by receiver) struct interface type const |
| Rust | rs | tree-sitter-rust 0.24 | function method struct enum trait impl module const type macro |
| Java | java | tree-sitter-java 0.23 | class interface enum record method const (`final`) |
| C | c, h (no C++ content) | tree-sitter-c 0.24 | function struct enum type const macro |
| C++ | cc cpp cxx hpp hh hxx ipp, h (C++ content) | tree-sitter-cpp 0.23 | + class namespace, `a::B::f` |
| C# | cs | tree-sitter-c-sharp 0.23 | namespace class struct record interface enum method property const |
| Ruby | rb rake gemspec ru, Rakefile, Gemfile, `ruby` | tree-sitter-ruby 0.23 | module class method (incl. `self.`) const |
| PHP | php phtml | tree-sitter-php 0.25 | function class interface trait enum method const |
| Kotlin | kt kts | tree-sitter-kotlin-ng 1.1 | class interface enum object function const |
| Swift | swift | tree-sitter-swift 0.7 | class struct enum protocol extension function const |
| Scala | scala sc sbt | tree-sitter-scala 0.26 | class object trait enum function val type |
| Bash | sh bash zsh ksh, .bashrc, `bash`/`sh` | tree-sitter-bash 0.25 | function const (UPPER_CASE) |
| SQL | sql | tree-sitter-sequel 0.3 | table view index function |

Everything the Python aligner supported (py, js, ts, tsx, java, c, cpp, h) is
covered. Each language is a cargo feature (`lang-python` ... `lang-sql`, all on
by default; TypeScript and TSX share `lang-typescript`) so a build can drop
grammars.

### Licences

Every grammar crate and the `tree-sitter` runtime are **MIT**
as declared in each crate's `Cargo.toml` (`cargo metadata`);
`streaming-iterator` is MIT OR Apache-2.0. MIT is compatible with a
closed-source commercial product provided the copyright notices are reproduced
in the product's third-party notices; that list has to be generated at release
time. The published packages of `tree-sitter` (core), `-cpp`, `-java`,
`-kotlin-ng`, `-ruby` and `-typescript` do not ship a `LICENSE` file, so their
copyright lines must be taken from their repositories; this was not done. Not
verified: the licences of anything vendored inside the grammars beyond what the
crates declare.

### Binary size

Each grammar is behind a `lang-*` feature so its binary cost can be trimmed
per language. The large generated parsers (C++, Swift, Scala, Kotlin, PHP,
C#, TypeScript) are expected to dominate.

## Tests

```sh
cd node
cargo test -p swarm-code     # fixtures per language, tiling, budget, determinism, fallbacks
cargo run -p swarm-code --example show -- path/to/file [budget]       # symbols and chunks
cargo run -p swarm-code --example dump_tree -- path/to/file [lang]    # syntax tree, for writing queries
```

All tests are offline. `tests/fixtures/` holds one file per language.

## Not done and not verified

* **The real tokenizer.** Every test uses `ApproxCounter` or a byte counter.
  Budgets have not been run against the embed crate's tokenizer; the join with
  `ingest::TokenCounter` is an adapter that does not exist yet.
* **The seam in `ingest`.** `ingest::document::code` expects one element per
  top-level symbol; this crate returns chunks, not elements. Wiring is a
  merge-time decision. Nothing here was changed in `ingest`.
* **Queries are tested against one fixture per language**, not against real
  repositories. Known gaps: C/C++ declarations without bodies (prototypes) are
  not symbols; a declaration with several declarators (`const a = 1, b = 2`)
  yields only the first name; Kotlin `companion object` members are qualified
  by the outer class; Swift `init` and Kotlin secondary constructors are not
  symbols; TypeScript overload signatures after the first are separate
  `function` symbols; PHP file-scoped `namespace X;` does not qualify names;
  C++ `Scope::f` is classified `method` even when the scope is a namespace;
  SQL covers only create table/view/index/function; non-UTF-8 input is the
  caller's concern (`&str`).
* **Import graph.** RFC §8.1 recommends deleting the import-graph ranking
  boost; imports are not extracted.
* **Exact-identifier lookup** only gets the list of names (`defined_names`);
  the index-side use (boost) is outside this crate.
* **Error recovery is tree-sitter's.** See above for the swallowed-file case.
* **Timeout** is checked by tree-sitter's progress callback, which is called
  periodically, not on every byte; the overrun is small but not bounded by a
  fixed number. Tested only with a zero timeout.
* **Very long lines.** Minified files are cut at characters with
  `forced_split`; the cost of that path on multi-megabyte single lines is
  unmeasured.
