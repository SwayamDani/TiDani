//! Tree-sitter symbol extraction and code chunking for the node (RFC 0002
//! section 8.1).
//!
//! One parse of a file yields its symbols, the list of defined names for exact
//! identifier lookup, and chunks that tile the file within a token budget.
//!
//! ```
//! use code::{analyze, ApproxCounter, Options};
//! use std::path::Path;
//!
//! let src = "/// Adds.\npub fn add(a: i32, b: i32) -> i32 { a + b }\n";
//! let file = analyze(Path::new("lib.rs"), src, &ApproxCounter, &Options::default()).unwrap();
//! assert_eq!(file.defined_names, ["add"]);
//! assert_eq!(file.chunks[0].unit_ref.as_deref(), Some("add"));
//! ```

mod chunk;
mod guard;
mod lang;
mod symbols;
mod tokens;

pub use chunk::{ChunkError, CodeChunk, MIN_BUDGET};
pub use guard::{detect_generated, FallbackReason, GeneratedHint, Limits};
pub use lang::{detect, Language};
pub use symbols::{check_queries, Symbol, SymbolKind};
pub use tokens::{ApproxCounter, TokenCounter, TokenError};

use std::path::Path;

/// Options for [`analyze`].
#[derive(Debug, Clone)]
pub struct Options {
    /// Token budget of one chunk, context line included. Default 400 (RFC 0002
    /// section 3.5; the final figure is set by the phase 8 bake-off).
    pub budget_tokens: usize,
    /// Guard rails for the parser.
    pub limits: Limits,
}

impl Default for Options {
    fn default() -> Self {
        Options { budget_tokens: 400, limits: Limits::default() }
    }
}

/// How the file was understood.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Parsed without errors; chunks follow symbol boundaries.
    Parsed,
    /// Parsed, but the tree has error nodes. Symbols are still extracted from
    /// the valid parts; chunks inside an affected symbol or gap are cut at
    /// lines only.
    ParsedWithErrors,
    /// No syntax tree: chunks are a line-based split and there are no symbols.
    Fallback(FallbackReason),
}

/// Everything known about one code file after one parse.
#[derive(Debug, Clone)]
pub struct CodeFile {
    /// The language, when one was detected.
    pub language: Option<Language>,
    /// How the file was understood.
    pub status: Status,
    /// Symbols in source order (a container before its members).
    pub symbols: Vec<Symbol>,
    /// Distinct simple names of the symbols, in order of first appearance,
    /// for exact-identifier lookup.
    pub defined_names: Vec<String>,
    /// Chunks tiling the whole file.
    pub chunks: Vec<CodeChunk>,
    /// Cheap generated/minified signals; the file is not refused here.
    pub generated: GeneratedHint,
}

/// A failure of [`analyze`]: the budget or the counter. Parse problems are
/// not errors; they show up in [`CodeFile::status`].
pub type Error = ChunkError;

/// Detects the language from `path` and the content, parses once, extracts
/// symbols and chunks the file.
pub fn analyze(path: &Path, text: &str, counter: &dyn TokenCounter, opts: &Options) -> Result<CodeFile, Error> {
    match detect(path, text) {
        Some(lang) => analyze_as(lang, text, counter, opts),
        None => fallback(None, FallbackReason::UnknownLanguage, text, counter, opts),
    }
}

/// Like [`analyze`] for a known language.
pub fn analyze_as(lang: Language, text: &str, counter: &dyn TokenCounter, opts: &Options) -> Result<CodeFile, Error> {
    let tree = match guard::parse(lang, text, &opts.limits) {
        Ok(t) => t,
        Err(reason) => return fallback(Some(lang), reason, text, counter, opts),
    };
    let symbols = match symbols::extract(lang, &tree, text) {
        Ok(s) => s,
        Err(_) => return fallback(Some(lang), FallbackReason::QueryFailed, text, counter, opts),
    };
    let chunks = chunk::Chunker::new(text, &symbols, Some(&tree), counter, opts.budget_tokens)?.run()?;
    let status = if tree.root_node().has_error() { Status::ParsedWithErrors } else { Status::Parsed };
    Ok(CodeFile {
        language: Some(lang),
        status,
        defined_names: defined_names(&symbols),
        symbols,
        chunks,
        generated: detect_generated(text),
    })
}

/// Symbols only, without chunking; for callers that need no chunks.
pub fn extract_symbols(lang: Language, text: &str, limits: &Limits) -> Result<Vec<Symbol>, FallbackReason> {
    let tree = guard::parse(lang, text, limits)?;
    symbols::extract(lang, &tree, text).map_err(|_| FallbackReason::QueryFailed)
}

/// Line-based chunks for any text (no language, no symbols), under the same
/// budget rules.
pub fn chunk_lines(text: &str, counter: &dyn TokenCounter, budget_tokens: usize) -> Result<Vec<CodeChunk>, Error> {
    chunk::Chunker::new(text, &[], None, counter, budget_tokens)?.run()
}

fn fallback(
    language: Option<Language>,
    reason: FallbackReason,
    text: &str,
    counter: &dyn TokenCounter,
    opts: &Options,
) -> Result<CodeFile, Error> {
    Ok(CodeFile {
        language,
        status: Status::Fallback(reason),
        symbols: Vec::new(),
        defined_names: Vec::new(),
        chunks: chunk_lines(text, counter, opts.budget_tokens)?,
        generated: detect_generated(text),
    })
}

fn defined_names(symbols: &[Symbol]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    symbols.iter().filter(|s| seen.insert(s.name.as_str())).map(|s| s.name.clone()).collect()
}
