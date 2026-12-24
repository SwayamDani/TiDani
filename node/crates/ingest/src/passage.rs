//! Passage selection on read (RFC 0002 §3.5, §7).
//!
//! A ~400-token chunk is too much to return for a precise question, so the
//! node returns the passage of the chunk that best matches the question,
//! with its byte position in the chunk. Query terms are always kept: every
//! content term of the question that occurs in the chunk occurs in what is
//! returned.
//!
//! # Method
//!
//! 1. The chunk is cut into units: lines for code and for structured blocks
//!    (tables, lists, headings), sentences otherwise ([`crate::segment`]). A
//!    unit longer than half of `max_bytes` is cut further at whitespace.
//! 2. Question and units are tokenised with the shared tokenizer
//!    (`swarm-tokenizer`, the same terms the keyword index uses). Stop
//!    words are dropped from the question. A term weighs
//!    `ln(1 + units / units_with_term)` (rarer within the chunk = more
//!    telling), times 1.5 for identifier-like terms.
//! 3. Every run of consecutive units of at most `max_bytes` is scored by
//!    the summed weight of the distinct question terms it contains
//!    (keyword-only: works with no model). With a query vector and an
//!    embedding callback ([`select_dense`]), the best keyword windows (and
//!    the chunk's leading windows) are embedded and rescored as
//!    `cosine + DENSE_KEYWORD_WEIGHT * keyword / best keyword`.
//! 4. The best window is widened with neighbouring units (following ones
//!    first) up to `max_bytes`.
//! 5. Any question term in the chunk that the window misses is added as the
//!    shortest unit holding it (a separate passage). Adjacent passages are
//!    merged.
//!
//! Output size: one window of at most `max_bytes`, plus at most one unit of
//! at most `max_bytes / 2` per missed term (question terms are capped at
//! [`MAX_QUERY_TERMS`]). A chunk no longer than `max_bytes` is returned
//! whole.

use crate::error::Result;
use crate::segment::{self, lines, sentences};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use swarm_tokenizer::{tokenize_document, tokenize_query};

/// Question terms considered; the rest are ignored.
pub const MAX_QUERY_TERMS: usize = 32;

/// Weight of the normalised keyword score next to the cosine in
/// [`select_dense`].
pub const DENSE_KEYWORD_WEIGHT: f32 = 0.5;

/// Windows embedded by [`select_dense`].
pub const DENSE_CANDIDATES: usize = 8;

/// English function words dropped from questions. Only weighting: a
/// question made only of stop words keeps them.
const STOP: &[&str] = &[
    "a",
    "about",
    "above",
    "after",
    "again",
    "against",
    "all",
    "am",
    "an",
    "and",
    "any",
    "are",
    "as",
    "at",
    "be",
    "because",
    "been",
    "before",
    "being",
    "below",
    "between",
    "both",
    "but",
    "by",
    "can",
    "could",
    "did",
    "do",
    "does",
    "doing",
    "down",
    "during",
    "each",
    "few",
    "for",
    "from",
    "further",
    "had",
    "has",
    "have",
    "having",
    "he",
    "her",
    "here",
    "hers",
    "him",
    "his",
    "how",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "itself",
    "just",
    "me",
    "more",
    "most",
    "my",
    "no",
    "nor",
    "not",
    "now",
    "of",
    "off",
    "on",
    "once",
    "only",
    "or",
    "other",
    "our",
    "ours",
    "out",
    "over",
    "own",
    "same",
    "she",
    "should",
    "so",
    "some",
    "such",
    "than",
    "that",
    "the",
    "their",
    "theirs",
    "them",
    "then",
    "there",
    "these",
    "they",
    "this",
    "those",
    "through",
    "to",
    "too",
    "under",
    "until",
    "up",
    "very",
    "was",
    "we",
    "were",
    "what",
    "when",
    "where",
    "which",
    "while",
    "who",
    "whom",
    "why",
    "will",
    "with",
    "would",
    "you",
    "your",
    "yours",
    "much",
    "many",
    "s",
    "t",
    "according",
    "tell",
    "say",
    "says",
];

/// Settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassageOptions {
    /// Largest main passage, in bytes (default 600, about 150 tokens of
    /// English).
    pub max_bytes: usize,
    /// Units are lines, not sentences (code chunks).
    pub code: bool,
}

impl Default for PassageOptions {
    fn default() -> Self {
        PassageOptions { max_bytes: 600, code: false }
    }
}

/// One returned passage: a byte range of the chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct Passage {
    /// Start byte in the chunk.
    pub start: usize,
    /// End byte in the chunk (exclusive).
    pub end: usize,
    /// The window's score (0 for passages added only to keep a term).
    pub score: f32,
}

/// The selection for one chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    /// Passages in chunk order, disjoint.
    pub passages: Vec<Passage>,
    /// The whole chunk was returned (it was small enough, or could not be
    /// cut without losing a term).
    pub whole: bool,
}

impl Selection {
    /// Bytes returned.
    pub fn bytes(&self) -> usize {
        self.passages.iter().map(|p| p.end - p.start).sum()
    }

    /// The passages' texts.
    pub fn texts<'a>(&self, chunk: &'a str) -> Vec<&'a str> {
        self.passages.iter().map(|p| &chunk[p.start..p.end]).collect()
    }
}

/// Content terms of a question with their identifier-likeness, in order,
/// at most [`MAX_QUERY_TERMS`].
pub fn query_terms(question: &str) -> Vec<(String, bool)> {
    let all = tokenize_query(question);
    let content: Vec<(String, bool)> =
        all.iter().filter(|t| !STOP.contains(&t.term.as_str())).map(|t| (t.term.clone(), t.rare)).collect();
    let mut v = if content.is_empty() { all.into_iter().map(|t| (t.term, t.rare)).collect() } else { content };
    v.truncate(MAX_QUERY_TERMS);
    v
}

/// Terms of a text, as the keyword index sees them.
fn term_set(text: &str) -> HashSet<String> {
    tokenize_document(text).into_iter().map(|t| t.term).collect()
}

/// Units of the chunk (see the module docs).
fn units(chunk: &str, opts: &PassageOptions) -> Vec<Range<usize>> {
    let half = (opts.max_bytes / 2).max(16);
    let mut out = Vec::new();
    let mut push = |r: Range<usize>| {
        let r = segment::trim(chunk, r);
        if r.is_empty() {
            return;
        }
        // Cut long units at whitespace.
        let mut start = r.start;
        while r.end - start > half {
            let mut cut = start + half;
            while !chunk.is_char_boundary(cut) {
                cut -= 1;
            }
            if let Some(ws) = chunk[start..cut].rfind(char::is_whitespace) {
                if ws > 0 {
                    cut = start + ws;
                }
            }
            if cut <= start {
                cut = start + half;
                while !chunk.is_char_boundary(cut) {
                    cut += 1;
                }
            }
            let piece = segment::trim(chunk, start..cut);
            if !piece.is_empty() {
                out.push(piece);
            }
            start = cut;
        }
        let rest = segment::trim(chunk, start..r.end);
        if !rest.is_empty() {
            out.push(rest);
        }
    };
    if opts.code {
        for l in lines(chunk, 0..chunk.len()) {
            push(l);
        }
        return out;
    }
    // Blocks at blank lines.
    let mut block_start = 0usize;
    let mut pos = 0usize;
    let bytes = chunk.as_bytes();
    let mut blocks = Vec::new();
    while pos <= chunk.len() {
        let end = memchr::memchr(b'\n', &bytes[pos.min(chunk.len())..]).map(|o| pos + o).unwrap_or(chunk.len());
        if chunk[pos.min(end)..end].trim().is_empty() && end > block_start {
            blocks.push(block_start..end);
            block_start = end;
        }
        pos = end + 1;
    }
    if block_start < chunk.len() {
        blocks.push(block_start..chunk.len());
    }
    for b in blocks {
        let ls: Vec<Range<usize>> = lines(chunk, b.clone()).collect();
        let structured = ls.len() >= 2
            && ls.iter().any(|l| {
                let t = chunk[l.clone()].trim_start();
                t.starts_with(['#', '|']) || t.contains('\t') || crate::document::text::list_marker_len(t).is_some()
            });
        if structured {
            for l in ls {
                push(l);
            }
        } else {
            for s in sentences(chunk, b) {
                push(s);
            }
        }
    }
    out
}

struct Prepared {
    /// Question terms.
    terms: Vec<String>,
    units: Vec<Range<usize>>,
    /// Index of each unit's question terms (into `weights`).
    unit_terms: Vec<Vec<usize>>,
    weights: Vec<f32>,
    /// Question terms present in the chunk.
    present: Vec<usize>,
}

fn prepare(chunk: &str, question: &str, opts: &PassageOptions) -> Prepared {
    let q = query_terms(question);
    let index: HashMap<&str, usize> = q.iter().enumerate().map(|(i, t)| (t.0.as_str(), i)).collect();
    let units = units(chunk, opts);
    let unit_terms: Vec<Vec<usize>> = units
        .iter()
        .map(|r| {
            let mut v: Vec<usize> =
                term_set(&chunk[r.clone()]).iter().filter_map(|t| index.get(t.as_str()).copied()).collect();
            v.sort_unstable();
            v
        })
        .collect();
    let mut uf = vec![0usize; q.len()];
    for ts in &unit_terms {
        for &t in ts {
            uf[t] += 1;
        }
    }
    let m = units.len().max(1) as f32;
    let weights: Vec<f32> = q
        .iter()
        .enumerate()
        .map(|(i, (_, rare))| {
            let base = if *rare { 1.5 } else { 1.0 };
            if uf[i] == 0 {
                0.0
            } else {
                base * (1.0 + m / uf[i] as f32).ln()
            }
        })
        .collect();
    let present = (0..q.len()).filter(|&i| uf[i] > 0).collect();
    Prepared { terms: q.into_iter().map(|t| t.0).collect(), units, unit_terms, weights, present }
}

/// Every window `[i, j]` of units within `max_bytes`, with its keyword
/// score, best first (ties: shorter, then earlier).
fn windows(p: &Prepared, max_bytes: usize) -> Vec<(f32, usize, usize)> {
    let n = p.units.len();
    let mut out = Vec::new();
    for i in 0..n {
        let mut seen = vec![false; p.weights.len()];
        let mut score = 0.0f32;
        for j in i..n {
            if j > i && p.units[j].end - p.units[i].start > max_bytes {
                break;
            }
            for &t in &p.unit_terms[j] {
                if !seen[t] {
                    seen[t] = true;
                    score += p.weights[t];
                }
            }
            out.push((score, i, j));
        }
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0).then((a.2 - a.1).cmp(&(b.2 - b.1))).then(a.1.cmp(&b.1)));
    out
}

/// Keyword-only selection. Needs no model.
pub fn select(chunk: &str, question: &str, opts: &PassageOptions) -> Selection {
    if let Some(s) = small(chunk, opts) {
        return s;
    }
    let p = prepare(chunk, question, opts);
    let ws = windows(&p, opts.max_bytes);
    let best = ws.first().map(|&(s, i, j)| (s, i, j));
    finish(chunk, &p, best, opts)
}

/// Selection with dense rescoring: `query_vec` is the question's embedding
/// and `embed` embeds candidate passages (same model, document side), one
/// vector per input, in order. Falls back to keyword order where the
/// callback returns fewer vectors.
pub fn select_dense<F>(
    chunk: &str,
    question: &str,
    opts: &PassageOptions,
    query_vec: &[f32],
    mut embed: F,
) -> Result<Selection>
where
    F: FnMut(&[&str]) -> Result<Vec<Vec<f32>>>,
{
    if let Some(s) = small(chunk, opts) {
        return Ok(s);
    }
    let p = prepare(chunk, question, opts);
    let ws = windows(&p, opts.max_bytes);
    let n = p.units.len();
    // Candidates: best keyword windows, widened to max_bytes so each is a
    // passage of the size that would be returned, then the leading windows.
    let mut cands: Vec<(f32, usize, usize)> = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |c: (f32, usize, usize), cands: &mut Vec<(f32, usize, usize)>| {
        let (i, j) = widen(&p, c.1, c.2, opts.max_bytes);
        if seen.insert((i, j)) {
            cands.push((c.0, i, j));
        }
    };
    for &c in ws.iter().filter(|c| c.0 > 0.0) {
        if cands.len() >= DENSE_CANDIDATES {
            break;
        }
        add(c, &mut cands);
    }
    let mut i = 0;
    while cands.len() < DENSE_CANDIDATES && i < n {
        let (a, b) = widen(&p, i, i, opts.max_bytes);
        add((0.0, a, b), &mut cands);
        i = b + 1;
    }
    let texts: Vec<&str> = cands.iter().map(|&(_, i, j)| &chunk[p.units[i].start..p.units[j].end]).collect();
    let vecs = embed(&texts)?;
    let kw_max = cands.iter().map(|c| c.0).fold(0.0f32, f32::max);
    let mut best: Option<(f32, usize, usize)> = None;
    for (k, &(kw, i, j)) in cands.iter().enumerate() {
        let cos = vecs.get(k).map(|v| dot(query_vec, v)).unwrap_or(0.0);
        let kwn = if kw_max > 0.0 { kw / kw_max } else { 0.0 };
        let s = cos + DENSE_KEYWORD_WEIGHT * kwn;
        if best.is_none_or(|b| s > b.0) {
            best = Some((s, i, j));
        }
    }
    Ok(finish(chunk, &p, best, opts))
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn small(chunk: &str, opts: &PassageOptions) -> Option<Selection> {
    let r = segment::trim(chunk, 0..chunk.len());
    (r.len() <= opts.max_bytes).then(|| Selection {
        passages: if r.is_empty() { Vec::new() } else { vec![Passage { start: r.start, end: r.end, score: 0.0 }] },
        whole: true,
    })
}

/// Widens `[i, j]` with following, then preceding units up to `max_bytes`.
fn widen(p: &Prepared, mut i: usize, mut j: usize, max_bytes: usize) -> (usize, usize) {
    let n = p.units.len();
    loop {
        let mut grew = false;
        if j + 1 < n && p.units[j + 1].end - p.units[i].start <= max_bytes {
            j += 1;
            grew = true;
        }
        if i > 0 && p.units[j].end - p.units[i - 1].start <= max_bytes {
            i -= 1;
            grew = true;
        }
        if !grew {
            return (i, j);
        }
    }
}

fn finish(chunk: &str, p: &Prepared, best: Option<(f32, usize, usize)>, opts: &PassageOptions) -> Selection {
    let whole = || Selection {
        passages: vec![{
            let r = segment::trim(chunk, 0..chunk.len());
            Passage { start: r.start, end: r.end, score: 0.0 }
        }],
        whole: true,
    };
    let Some((score, i, j)) = best else {
        return whole();
    };
    let (i, j) = widen(p, i, j, opts.max_bytes);
    let mut chosen: Vec<(usize, usize, f32)> = vec![(i, j, score)];
    let mut covered: HashSet<usize> = (i..=j).flat_map(|u| p.unit_terms[u].iter().copied()).collect();
    // Keep every question term in the chunk: heaviest missing term first.
    let mut missing: Vec<usize> = p.present.iter().copied().filter(|t| !covered.contains(t)).collect();
    missing.sort_by(|a, b| p.weights[*b].total_cmp(&p.weights[*a]).then(a.cmp(b)));
    for t in missing {
        if covered.contains(&t) {
            continue;
        }
        let Some(u) =
            (0..p.units.len()).filter(|&u| p.unit_terms[u].contains(&t)).min_by_key(|&u| (p.units[u].len(), u))
        else {
            continue;
        };
        covered.extend(p.unit_terms[u].iter().copied());
        chosen.push((u, u, 0.0));
    }
    chosen.sort_by_key(|c| c.0);
    // Merge overlapping or adjacent unit runs.
    let mut passages: Vec<Passage> = Vec::new();
    for (a, b, s) in chosen {
        let r = p.units[a].start..p.units[b].end;
        if let Some(last) = passages.last_mut() {
            if r.start <= last.end || chunk[last.end..r.start].trim().is_empty() {
                last.end = last.end.max(r.end);
                last.score = last.score.max(s);
                continue;
            }
        }
        passages.push(Passage { start: r.start, end: r.end, score: s });
    }
    // Safety net for the guarantee: check by tokenising the chunk and the
    // passages directly. A unit cut can fall inside a term (a word longer
    // than half of `max_bytes`); then the whole chunk is returned.
    if !keeps_terms(chunk, p, &passages) {
        return whole();
    }
    Selection { passages, whole: false }
}

/// Whether the passages hold every question term the chunk holds.
fn keeps_terms(chunk: &str, p: &Prepared, passages: &[Passage]) -> bool {
    let in_chunk = term_set(chunk);
    let needed: Vec<&String> = p.terms.iter().filter(|t| in_chunk.contains(*t)).collect();
    if needed.is_empty() {
        return true;
    }
    let in_passages: HashSet<String> = passages.iter().flat_map(|ps| term_set(&chunk[ps.start..ps.end])).collect();
    needed.iter().all(|t| in_passages.contains(*t))
}
