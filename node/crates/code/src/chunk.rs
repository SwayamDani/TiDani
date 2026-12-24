//! Chunking of one source file into token-budgeted, symbol-aware pieces.
//!
//! The chunks tile the file: they are contiguous, in order, start at byte 0
//! and end at the file's end, so no byte is lost and every span is exact.
//!
//! Algorithm:
//!
//! 1. The file is cut into *units*: each top-level symbol (with its leading
//!    comment and attributes, up to the end of its last line) and the code
//!    between symbols (imports, top-level statements).
//! 2. A unit that fits the budget is one piece. A container that does not fit
//!    is opened: its header, its members and the code between them become
//!    pieces, each tagged with the container's one-line signature as context.
//!    Any other unit that does not fit is cut at the shallowest syntax
//!    boundaries (lines where a syntax node starts at the line's first token)
//!    that make the parts fit, deeper boundaries for a part that still does
//!    not, then plain line boundaries, and only for a single line that alone
//!    exceeds the budget, at character boundaries (`forced_split`).
//! 3. Adjacent pieces are packed greedily while the exact token count of the
//!    result stays within the budget and their contexts agree.
//!
//! The budget counts the chunk's embedding text: the context line, a newline
//! and the span. Every chunk is verified against the counter before it is
//! returned.

use crate::symbols::Symbol;
use crate::tokens::{TokenCounter, TokenError};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use tree_sitter::Tree;

/// A failure while chunking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkError {
    /// The token counter failed.
    Token(TokenError),
    /// The budget is too small to hold even one character plus the context.
    BudgetTooSmall(usize),
}

impl std::fmt::Display for ChunkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChunkError::Token(e) => e.fmt(f),
            ChunkError::BudgetTooSmall(b) => write!(f, "token budget {b} is too small to chunk code"),
        }
    }
}

impl std::error::Error for ChunkError {}

impl From<TokenError> for ChunkError {
    fn from(e: TokenError) -> Self {
        ChunkError::Token(e)
    }
}

/// The smallest budget the chunker accepts.
pub const MIN_BUDGET: usize = 16;

/// One chunk of a code file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeChunk {
    /// Position in the file, from 0.
    pub ordinal: u32,
    /// Byte span in the file; `text[span]` is the chunk's own text.
    pub span: Range<usize>,
    /// Tokens of [`CodeChunk::embed_text`], as the counter measured them.
    pub tokens: u32,
    /// The index's `unit_kind`: a [`crate::SymbolKind`] name when the chunk is
    /// one symbol (or a symbol with its members), `"symbols"` for several
    /// unrelated ones, `"remainder"` for code outside any symbol and `"lines"`
    /// for the line-based fallback.
    pub unit_kind: &'static str,
    /// The index's `unit_ref`: the qualified name of the first symbol.
    pub unit_ref: Option<String>,
    /// One line naming the enclosing or split symbol, present when the span
    /// does not start with the symbol's own signature.
    pub context: Option<String>,
    /// Indexes into the file's symbol list of the symbols this chunk holds
    /// (or opens, for the header of a container).
    pub symbols: Vec<usize>,
    /// The chunk was cut inside a line because that line alone exceeded the
    /// budget.
    pub forced_split: bool,
}

impl CodeChunk {
    /// The text to embed and index: the context line, if any, then the span.
    pub fn embed_text(&self, src: &str) -> String {
        match &self.context {
            Some(c) => format!("{c}\n{}", &src[self.span.clone()]),
            None => src[self.span.clone()].to_string(),
        }
    }
}

#[derive(Debug, Clone)]
struct Piece {
    range: Range<usize>,
    /// Symbol whose one-line header is prepended.
    ctx: Option<usize>,
    /// Symbol whose own signature is already in the text.
    carries: Option<usize>,
    syms: Vec<usize>,
    forced: bool,
    lines: bool,
}

struct Unit {
    range: Range<usize>,
    syms: Vec<usize>,
    unreliable: bool,
}

pub(crate) struct Chunker<'a> {
    src: &'a str,
    symbols: &'a [Symbol],
    counter: &'a dyn TokenCounter,
    budget: usize,
    depth: BTreeMap<usize, u16>,
    errors: Vec<Range<usize>>,
    children: Vec<Vec<usize>>,
    roots: Vec<usize>,
    ctx_cache: Vec<Option<String>>,
    line_mode: bool,
}

impl<'a> Chunker<'a> {
    pub(crate) fn new(
        src: &'a str,
        symbols: &'a [Symbol],
        tree: Option<&Tree>,
        counter: &'a dyn TokenCounter,
        budget: usize,
    ) -> Result<Self, ChunkError> {
        if budget < MIN_BUDGET {
            return Err(ChunkError::BudgetTooSmall(budget));
        }
        let mut children = vec![Vec::new(); symbols.len()];
        let mut roots = Vec::new();
        for (i, s) in symbols.iter().enumerate() {
            match s.parent {
                Some(p) => children[p].push(i),
                None => roots.push(i),
            }
        }
        let (depth, errors) = tree.map(|t| depth_map(t, src)).unwrap_or_default();
        Ok(Chunker {
            src,
            symbols,
            counter,
            budget,
            depth,
            errors,
            children,
            roots,
            ctx_cache: vec![None; symbols.len()],
            line_mode: tree.is_none(),
        })
    }

    pub(crate) fn run(mut self) -> Result<Vec<CodeChunk>, ChunkError> {
        let whole = 0..self.src.len();
        if whole.is_empty() {
            return Ok(Vec::new());
        }
        let mut pieces = Vec::new();
        if self.line_mode {
            self.emit_gap(whole, None, None, false, &mut pieces)?;
        } else {
            self.emit_scope(whole, None, None, &mut pieces)?;
        }
        let packed = self.pack(pieces)?;
        self.finish(packed)
    }

    fn line_start(&self, pos: usize) -> usize {
        self.src.as_bytes()[..pos].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
    }

    fn after_newline(&self, end: usize) -> usize {
        if end == 0 {
            return 0;
        }
        if self.src.as_bytes()[end - 1] == b'\n' {
            return end;
        }
        self.src.as_bytes()[end..].iter().position(|&b| b == b'\n').map_or(self.src.len(), |i| end + i + 1)
    }

    fn ctx_line(&mut self, sym: usize) -> Result<String, ChunkError> {
        if let Some(c) = &self.ctx_cache[sym] {
            return Ok(c.clone());
        }
        let s = &self.symbols[sym];
        let one_line: String = s.signature.split_whitespace().collect::<Vec<_>>().join(" ");
        let cap = (self.budget / 4).max(4);
        let mut sig = one_line.as_str();
        let line = loop {
            let line = format!("{} {}: {}", s.kind.as_str(), s.qualified_name, sig);
            if self.counter.count(&line)? <= cap || sig.is_empty() {
                break line;
            }
            let mut cut = sig.len() / 2;
            while !sig.is_char_boundary(cut) {
                cut -= 1;
            }
            sig = &sig[..cut];
        };
        self.ctx_cache[sym] = Some(line.clone());
        Ok(line)
    }

    fn embed(&mut self, range: &Range<usize>, ctx: Option<usize>) -> Result<String, ChunkError> {
        let text = &self.src[range.clone()];
        Ok(match ctx {
            Some(c) => format!("{}\n{text}", self.ctx_line(c)?),
            None => text.to_string(),
        })
    }

    fn tokens(&mut self, range: &Range<usize>, ctx: Option<usize>) -> Result<usize, ChunkError> {
        let t = self.embed(range, ctx)?;
        Ok(self.counter.count(&t)?)
    }

    fn fits(&mut self, range: &Range<usize>, ctx: Option<usize>) -> Result<bool, ChunkError> {
        Ok(self.tokens(range, ctx)? <= self.budget)
    }

    /// Cuts `range` into units: member symbols and the code between them.
    fn tile(&self, range: &Range<usize>, owner: Option<usize>) -> Vec<Unit> {
        let kids: &[usize] = match owner {
            Some(o) => &self.children[o],
            None => &self.roots,
        };
        let blank = |r: Range<usize>| self.src[r].trim().is_empty();
        let mut units: Vec<Unit> = Vec::new();
        let mut pos = range.start;
        for &c in kids {
            let s = &self.symbols[c];
            let mut st = self.line_start(s.leading_start).max(range.start);
            let en = self.after_newline(s.span.end).min(range.end);
            if st < pos {
                // Shares a line with the previous symbol.
                if let Some(last) = units.last_mut().filter(|u| !u.syms.is_empty()) {
                    last.range.end = last.range.end.max(en);
                    last.syms.push(c);
                    last.unreliable |= s.has_error;
                    pos = last.range.end;
                    continue;
                }
                st = pos;
            }
            if en <= st {
                continue;
            }
            if st > pos {
                if blank(pos..st) {
                    match units.last_mut() {
                        Some(last) => last.range.end = st,
                        None => st = pos,
                    }
                } else {
                    units.push(Unit { range: pos..st, syms: vec![], unreliable: false });
                }
            }
            units.push(Unit { range: st..en, syms: vec![c], unreliable: s.has_error });
            pos = en;
        }
        if pos < range.end {
            if blank(pos..range.end) && !units.is_empty() {
                if let Some(last) = units.last_mut() {
                    last.range.end = range.end;
                }
            } else {
                units.push(Unit { range: pos..range.end, syms: vec![], unreliable: false });
            }
        }
        for u in &mut units {
            if u.syms.is_empty() {
                u.unreliable = self.errors.iter().any(|e| e.start < u.range.end && u.range.start < e.end);
            }
        }
        units
    }

    fn emit_scope(
        &mut self,
        range: Range<usize>,
        owner: Option<usize>,
        outer_ctx: Option<usize>,
        out: &mut Vec<Piece>,
    ) -> Result<(), ChunkError> {
        let units = self.tile(&range, owner);
        for (i, u) in units.into_iter().enumerate() {
            if u.syms.is_empty() {
                match owner {
                    Some(o) if i == 0 => {
                        // The container's own header.
                        self.emit_gap_with(u.range, outer_ctx, Some(o), Some(o), Some(o), u.unreliable, out)?
                    }
                    Some(o) => self.emit_gap_with(u.range, Some(o), Some(o), None, Some(o), u.unreliable, out)?,
                    None => self.emit_gap_with(u.range, None, None, None, None, u.unreliable, out)?,
                }
            } else {
                self.emit_unit(u, owner, out)?;
            }
        }
        Ok(())
    }

    fn emit_gap(
        &mut self,
        range: Range<usize>,
        ctx: Option<usize>,
        owner: Option<usize>,
        unreliable: bool,
        out: &mut Vec<Piece>,
    ) -> Result<(), ChunkError> {
        self.emit_gap_with(range, ctx, ctx, None, owner, unreliable, out)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_gap_with(
        &mut self,
        range: Range<usize>,
        first_ctx: Option<usize>,
        later_ctx: Option<usize>,
        carries: Option<usize>,
        owner: Option<usize>,
        unreliable: bool,
        out: &mut Vec<Piece>,
    ) -> Result<(), ChunkError> {
        let syms: Vec<usize> = owner.into_iter().collect();
        self.split_into_pieces(range, first_ctx, later_ctx, carries, syms, unreliable, out)
    }

    fn emit_unit(&mut self, u: Unit, scope: Option<usize>, out: &mut Vec<Piece>) -> Result<(), ChunkError> {
        if self.fits(&u.range, scope)? {
            out.push(Piece { range: u.range, ctx: scope, carries: None, syms: u.syms, forced: false, lines: false });
            return Ok(());
        }
        if let [s] = u.syms[..] {
            if !self.children[s].is_empty() && !u.unreliable {
                return self.emit_scope(u.range, Some(s), scope, out);
            }
            return self.split_into_pieces(u.range, scope, Some(s), Some(s), u.syms, u.unreliable, out);
        }
        self.split_into_pieces(u.range, scope, scope, None, u.syms, u.unreliable, out)
    }

    #[allow(clippy::too_many_arguments)]
    fn split_into_pieces(
        &mut self,
        range: Range<usize>,
        first_ctx: Option<usize>,
        later_ctx: Option<usize>,
        carries: Option<usize>,
        syms: Vec<usize>,
        unreliable: bool,
        out: &mut Vec<Piece>,
    ) -> Result<(), ChunkError> {
        let levels = if unreliable { Vec::new() } else { self.levels_for(&range) };
        let mut parts = Vec::new();
        self.split_range(range, later_ctx.or(first_ctx), &levels, &mut parts)?;
        for (i, (r, forced)) in parts.into_iter().enumerate() {
            out.push(Piece {
                range: r,
                ctx: if i == 0 { first_ctx } else { later_ctx },
                carries: if i == 0 { carries } else { None },
                syms: syms.clone(),
                forced,
                lines: self.line_mode,
            });
        }
        Ok(())
    }

    fn levels_for(&self, r: &Range<usize>) -> Vec<u16> {
        if r.end <= r.start + 1 {
            return Vec::new();
        }
        let set: BTreeSet<u16> = self.depth.range(r.start + 1..r.end).map(|(_, d)| *d).collect();
        set.into_iter().collect()
    }

    fn split_range(
        &mut self,
        r: Range<usize>,
        ctx: Option<usize>,
        levels: &[u16],
        out: &mut Vec<(Range<usize>, bool)>,
    ) -> Result<(), ChunkError> {
        if self.fits(&r, ctx)? {
            out.push((r, false));
            return Ok(());
        }
        if let Some((&d, rest)) = levels.split_first() {
            let cuts: Vec<usize> =
                self.depth.range(r.start + 1..r.end).filter(|(_, dep)| **dep <= d).map(|(p, _)| *p).collect();
            if cuts.is_empty() {
                return self.split_range(r, ctx, rest, out);
            }
            for atom in atoms(&r, &cuts) {
                self.split_range(atom, ctx, rest, out)?;
            }
            return Ok(());
        }
        // Line level.
        let bytes = self.src.as_bytes();
        let cuts: Vec<usize> =
            (r.start..r.end.saturating_sub(1)).filter(|&i| bytes[i] == b'\n').map(|i| i + 1).collect();
        if cuts.is_empty() {
            return self.force_split(r, ctx, out);
        }
        for atom in atoms(&r, &cuts) {
            if self.fits(&atom, ctx)? {
                out.push((atom, false));
            } else {
                self.force_split(atom, ctx, out)?;
            }
        }
        Ok(())
    }

    fn snap_down(&self, mut p: usize) -> usize {
        while !self.src.is_char_boundary(p) {
            p -= 1;
        }
        p
    }

    fn force_split(
        &mut self,
        r: Range<usize>,
        ctx: Option<usize>,
        out: &mut Vec<(Range<usize>, bool)>,
    ) -> Result<(), ChunkError> {
        let mut start = r.start;
        while start < r.end {
            let first = self.src[start..].chars().next().map_or(start + 1, |c| start + c.len_utf8()).min(r.end);
            if !self.fits(&(start..first), ctx)? {
                return Err(ChunkError::BudgetTooSmall(self.budget));
            }
            let mut lo = first;
            let mut step = self.budget * 4;
            // Grow until the end or the first size that does not fit.
            let mut hi = loop {
                if lo >= r.end {
                    break r.end;
                }
                let cand = self.snap_down((lo + step).min(r.end)).max(lo);
                if cand == lo {
                    break r.end;
                }
                if self.fits(&(start..cand), ctx)? {
                    lo = cand;
                    step *= 2;
                } else {
                    break cand;
                }
            };
            if lo < r.end {
                // lo fits, hi does not: binary search on character boundaries.
                while hi > lo {
                    let mut mid = self.snap_down(lo + (hi - lo) / 2);
                    if mid <= lo {
                        mid = lo + self.src[lo..].chars().next().map_or(1, char::len_utf8);
                    }
                    if mid >= hi {
                        break;
                    }
                    if self.fits(&(start..mid), ctx)? {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
            }
            let mut end = lo.min(r.end);
            if end < r.end {
                // Prefer to stop after whitespace in the last quarter.
                let window = &self.src[start..end];
                if let Some(i) = window.rfind(char::is_whitespace) {
                    let after = i + window[i..].chars().next().map_or(1, char::len_utf8);
                    if after > (end - start) * 3 / 4 {
                        end = start + after;
                    }
                }
            }
            out.push((start..end, true));
            start = end;
        }
        Ok(())
    }

    fn can_merge(a: &Piece, b: &Piece) -> bool {
        a.ctx == b.ctx || (a.carries.is_some() && a.carries == b.ctx)
    }

    fn pack(&mut self, pieces: Vec<Piece>) -> Result<Vec<Piece>, ChunkError> {
        let mut out: Vec<Piece> = Vec::new();
        for p in pieces {
            if let Some(last) = out.last_mut() {
                if Self::can_merge(last, &p) {
                    let merged = last.range.start..p.range.end;
                    let ctx = last.ctx;
                    // Counting needs &mut self, so work on copies.
                    let candidate = merged.clone();
                    let ok = {
                        let text = self.embed(&candidate, ctx)?;
                        self.counter.count(&text)? <= self.budget
                    };
                    if let Some(last) = out.last_mut() {
                        if ok {
                            last.range = merged;
                            for s in p.syms {
                                if !last.syms.contains(&s) {
                                    last.syms.push(s);
                                }
                            }
                            last.forced |= p.forced;
                            continue;
                        }
                    }
                }
            }
            out.push(p);
        }
        Ok(out)
    }

    fn finish(&mut self, packed: Vec<Piece>) -> Result<Vec<CodeChunk>, ChunkError> {
        let mut chunks = Vec::with_capacity(packed.len());
        for (i, p) in packed.into_iter().enumerate() {
            let tokens = self.tokens(&p.range, p.ctx)?;
            if tokens > self.budget {
                // Unreachable by construction; refuse rather than exceed.
                return Err(ChunkError::BudgetTooSmall(self.budget));
            }
            let (unit_kind, unit_ref) = self.unit_of(&p);
            let context = match p.ctx {
                Some(c) => Some(self.ctx_line(c)?),
                None => None,
            };
            chunks.push(CodeChunk {
                ordinal: i as u32,
                span: p.range,
                tokens: tokens as u32,
                unit_kind,
                unit_ref,
                context,
                symbols: p.syms,
                forced_split: p.forced,
            });
        }
        Ok(chunks)
    }

    fn unit_of(&self, p: &Piece) -> (&'static str, Option<String>) {
        let Some(&first) = p.syms.first() else {
            return (if p.lines { "lines" } else { "remainder" }, None);
        };
        let f = &self.symbols[first];
        let nested = p.syms[1..].iter().all(|&s| {
            let mut cur = self.symbols[s].parent;
            while let Some(c) = cur {
                if c == first {
                    return true;
                }
                cur = self.symbols[c].parent;
            }
            false
        });
        let kind = if nested { f.kind.as_str() } else { "symbols" };
        (kind, Some(f.qualified_name.clone()))
    }
}

fn atoms(r: &Range<usize>, cuts: &[usize]) -> Vec<Range<usize>> {
    let mut out = Vec::with_capacity(cuts.len() + 1);
    let mut s = r.start;
    for &c in cuts {
        if c > s && c < r.end {
            out.push(s..c);
            s = c;
        }
    }
    out.push(s..r.end);
    out
}

/// For every line whose first token starts a syntax node, the smallest depth
/// of such a node; and the byte ranges of parse errors.
fn depth_map(tree: &Tree, src: &str) -> (BTreeMap<usize, u16>, Vec<Range<usize>>) {
    let mut map: BTreeMap<usize, u16> = BTreeMap::new();
    let mut errors = Vec::new();
    let bytes = src.as_bytes();
    let mut cursor = tree.walk();
    let mut depth: u16 = 0;
    'walk: loop {
        let node = cursor.node();
        if node.is_error() || node.is_missing() {
            errors.push(node.start_byte()..node.end_byte().max(node.start_byte() + 1));
        }
        if node.is_named() && node.start_byte() > 0 {
            let s = node.start_byte();
            let ls = bytes[..s].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            if ls > 0 && bytes[ls..s].iter().all(|b| b.is_ascii_whitespace()) {
                let e = map.entry(ls).or_insert(depth);
                *e = (*e).min(depth);
            }
        }
        if cursor.goto_first_child() {
            depth = depth.saturating_add(1);
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                continue 'walk;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
            depth = depth.saturating_sub(1);
        }
    }
    (map, errors)
}
