#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]
//! Chunker guarantees, offline (no model).

use ingest::chunker::{Chunk, Chunker, ChunkerConfig};
use ingest::document::{self, Element, ElementKind, Format, Unit};
use ingest::tokens::{HeuristicCounter, TokenCounter};
use ingest::Result;
use proptest::prelude::*;
use std::ops::Range;

/// Not additive: one extra token per non-empty text, like a special token.
/// Forces the chunker's recount path.
struct PrefixCounter(HeuristicCounter);

impl TokenCounter for PrefixCounter {
    fn count(&self, text: &str) -> Result<usize> {
        let n = self.0.count(text)?;
        Ok(if n > 0 { n + 1 } else { 0 })
    }
    fn token_spans(&self, text: &str) -> Result<Vec<Range<usize>>> {
        self.0.token_spans(text)
    }
}

fn counter() -> HeuristicCounter {
    HeuristicCounter { max_tokens: None, ..Default::default() }
}

fn run<C: TokenCounter>(text: &str, format: &Format, budget: usize, c: C) -> Vec<Chunk> {
    let ch = Chunker::new(ChunkerConfig::with_budget(budget), c).unwrap();
    ch.chunks(text, document::parse(text, format)).collect::<Result<Vec<_>>>().unwrap()
}

/// Spans in order, disjoint, on char boundaries, within budget, and every
/// non-whitespace byte covered.
fn check_invariants<C: TokenCounter>(text: &str, chunks: &[Chunk], budget: usize, c: &C) {
    let mut covered = vec![false; text.len()];
    let mut prev_end = 0;
    for (i, ch) in chunks.iter().enumerate() {
        assert_eq!(ch.ordinal as usize, i);
        assert!(ch.start < ch.end, "empty chunk {ch:?}");
        assert!(ch.start >= prev_end, "overlap at chunk {i}");
        assert!(text.is_char_boundary(ch.start) && text.is_char_boundary(ch.end));
        let t = ch.text(text);
        assert_eq!(t, &text[ch.start..ch.end]);
        let exact = c.count(t).unwrap();
        assert!(exact <= budget, "chunk {i} has {exact} > {budget} tokens: {t:?}");
        assert_eq!(exact, ch.tokens as usize, "recorded tokens differ for chunk {i}");
        assert_eq!(ch.text_hash, ingest::chunker::text_hash(t));
        for b in covered.iter_mut().take(ch.end).skip(ch.start) {
            *b = true;
        }
        prev_end = ch.end;
    }
    for (i, ch) in text.char_indices() {
        if !ch.is_whitespace() {
            assert!(covered[i], "byte {i} ({ch:?}) not in any chunk");
        }
    }
}

#[test]
fn spans_exact_on_multibyte_and_crlf() {
    let mut text = String::new();
    for i in 0..60 {
        text.push_str(&format!("Ünïcödé paragraph {i} with emoji 🦀🦀 and 中文句子在这里。Straße — “quoted”.\r\n"));
        if i % 3 == 0 {
            text.push_str("\r\n");
        }
    }
    for fmt in [Format::PlainText, Format::Markdown] {
        for budget in [8, 20, 60, 400] {
            let c = run(&text, &fmt, budget, counter());
            check_invariants(&text, &c, budget, &counter());
            for ch in &c {
                assert!(!ch.text(&text).ends_with('\r'), "CR left at chunk end");
            }
        }
    }
}

#[test]
fn deterministic() {
    let text = include_str!("../src/chunker.rs");
    let a = run(text, &Format::Code { language: Some("rust".into()) }, 120, counter());
    let b = run(text, &Format::Code { language: Some("rust".into()) }, 120, counter());
    assert_eq!(a, b);
    assert!(a.len() > 10);
}

/// A table of at least `own_chunk_table_rows` rows gets chunks of its own:
/// the prose before and after it is in other chunks, a heading directly
/// before it stays with it. Small tables, and the setting at 0, change
/// nothing.
#[test]
fn tables_get_chunks_of_their_own() {
    let prose = "The supplier review covered delivery times and the renewal of several contracts this spring.";
    let table = "| Supplier | Annual fee |\n|---|---|\n| Wuthbrix Security | 16,821 EUR |\n| Myncland Catering | 15,840 EUR |\n| Seasfer Cleaning | 16,176 EUR |";
    let text = format!("{prose}\n\n## Fees\n\n{table}\n\n{prose}\n");
    let chunk = |cfg: ChunkerConfig| {
        let ch = Chunker::new(cfg, counter()).unwrap();
        ch.chunks(&text, document::parse(&text, &Format::Markdown)).collect::<Result<Vec<_>>>().unwrap()
    };
    let c = chunk(ChunkerConfig::default());
    check_invariants(&text, &c, 400, &counter());
    let texts: Vec<&str> = c.iter().map(|ch| ch.text(&text)).collect();
    assert_eq!(texts.len(), 3, "{texts:#?}");
    assert_eq!(texts[0], prose);
    assert!(texts[1].starts_with("## Fees") && texts[1].ends_with("16,176 EUR |"), "{texts:#?}");
    assert_eq!(texts[2], prose);

    let off = chunk(ChunkerConfig { own_chunk_table_rows: 0, ..ChunkerConfig::default() });
    assert_eq!(off.len(), 1);

    // Two rows (header and one data row, plus the markdown rule) are below a
    // threshold of 4: no change.
    let small = format!("{prose}\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n{prose}\n");
    let ch = Chunker::new(ChunkerConfig { own_chunk_table_rows: 4, ..ChunkerConfig::default() }, counter()).unwrap();
    let c = ch.chunks(&small, document::parse(&small, &Format::Markdown)).collect::<Result<Vec<_>>>().unwrap();
    assert_eq!(c.len(), 1);
}

#[test]
fn table_rows_never_split() {
    let mut text = String::from("# Prices\n\n| item | price | note |\n|---|---|---|\n");
    for i in 0..200 {
        text.push_str(&format!("| widget number {i} | {i}.50 EUR | in stock at depot {i} |\n"));
    }
    text.push_str("\nAfter the table.\n");
    let c = run(&text, &Format::Markdown, 100, counter());
    check_invariants(&text, &c, 100, &counter());
    assert!(c.len() > 5);
    let mut pos = 0;
    for line in text.lines() {
        let r = pos..pos + line.len();
        pos += line.len() + 1;
        if line.trim().is_empty() {
            continue;
        }
        let inside = c.iter().filter(|ch| ch.start <= r.start && r.end <= ch.end).count();
        assert_eq!(inside, 1, "row {line:?} split across chunks");
    }
    // Continuation chunks carry the header row as context.
    let header = "| item | price | note |";
    let later: Vec<_> = c.iter().skip(1).filter(|ch| ch.table_header.is_some()).collect();
    assert!(!later.is_empty());
    for ch in later {
        assert_eq!(&text[ch.table_header.clone().unwrap()], header);
    }
    assert!(c.iter().all(|ch| !ch.forced_split));
}

#[test]
fn code_lines_never_split() {
    let mut text = String::new();
    for f in 0..40 {
        text.push_str(&format!("fn function_{f}(x: u32) -> u32 {{\n"));
        for l in 0..3 {
            text.push_str(&format!("    let v{l} = x.wrapping_mul({l}) + {f}; // step {l}\n"));
        }
        text.push_str("    x\n}\n\n");
    }
    let c = run(&text, &Format::Code { language: None }, 90, counter());
    check_invariants(&text, &c, 90, &counter());
    let mut pos = 0;
    for line in text.lines() {
        let r = pos..pos + line.len();
        pos += line.len() + 1;
        if line.trim().is_empty() {
            continue;
        }
        assert!(c.iter().any(|ch| ch.start <= r.start && r.end <= ch.end), "line {line:?} split");
    }
    // Most chunks start at a function (indent-0 line after a blank line).
    let at_fn = c.iter().filter(|ch| ch.text(&text).starts_with("fn ")).count();
    assert!(at_fn * 2 >= c.len(), "{at_fn} of {} chunks start at fn", c.len());
}

#[test]
fn oversized_elements_split_at_sentences_then_tokens() {
    // One paragraph of many sentences.
    let para: String = (0..80).map(|i| format!("Sentence number {i} says something about topic {i}. ")).collect();
    let c = run(&para, &Format::PlainText, 50, counter());
    check_invariants(&para, &c, 50, &counter());
    for ch in &c {
        assert!(ch.text(&para).ends_with('.'), "cut inside a sentence: {:?}", ch.text(&para));
        assert!(!ch.forced_split);
    }
    // One sentence with no breaks at all: token cuts, flagged.
    let long: String = (0..500).map(|i| format!("word{i} ")).collect();
    let c = run(&long, &Format::PlainText, 50, counter());
    check_invariants(&long, &c, 50, &counter());
    assert!(c.len() >= 10);
    assert!(c.iter().all(|ch| ch.forced_split));
    // Cuts fall at word ends.
    for ch in &c {
        let t = ch.text(&long);
        assert!(t.starts_with("word") && t.split(' ').all(|w| w.starts_with("word")), "{t:?}");
    }
    // A single code line longer than the budget.
    let line = format!("let x = [{}];\n", (0..300).map(|i| i.to_string()).collect::<Vec<_>>().join(", "));
    let c = run(&line, &Format::Code { language: None }, 40, counter());
    check_invariants(&line, &c, 40, &counter());
    assert!(c.len() > 1 && c.iter().all(|ch| ch.forced_split));
}

#[test]
fn heading_path_and_headings_travel_with_content() {
    let mut text = String::from("# Guide\n\nIntro.\n\n## Install\n\n");
    for i in 0..30 {
        text.push_str(&format!("Install step {i} explains what to run and why it matters.\n\n"));
    }
    text.push_str("### Linux\n\n");
    for i in 0..30 {
        text.push_str(&format!("On Linux, step {i} uses the package manager to fetch things.\n\n"));
    }
    let c = run(&text, &Format::Markdown, 60, counter());
    check_invariants(&text, &c, 60, &counter());
    for ch in &c {
        let t = ch.text(&text);
        // A heading is never the last thing in a chunk.
        let last_line = t.lines().last().unwrap();
        assert!(!last_line.starts_with('#'), "dangling heading in {t:?}");
    }
    let linux: Vec<_> = c.iter().filter(|ch| ch.text(&text).starts_with("On Linux")).collect();
    assert!(!linux.is_empty());
    for ch in linux {
        assert_eq!(ch.heading_path_text(&text), "Guide > Install > Linux");
        let (kind, r) = ch.unit_ref(&text);
        assert_eq!(kind, 5);
        assert_eq!(r.as_deref(), Some("Guide > Install > Linux"));
    }
    // The chunk holding "### Linux" starts with it and its path is its ancestors.
    let h = c.iter().find(|ch| ch.text(&text).contains("### Linux")).unwrap();
    assert!(h.text(&text).starts_with("### Linux"), "{:?}", h.text(&text));
    assert_eq!(h.heading_path_text(&text), "Guide > Install");
    // Embedding context: path prepended, chunk text unchanged.
    let counter = counter();
    let chunker = Chunker::new(ChunkerConfig::with_budget(60), &counter).unwrap();
    let e = chunker.embed_text(h, &text).unwrap();
    assert!(e.starts_with("Guide > Install\n### Linux"));
}

#[test]
fn slides_are_hard_boundaries_pages_are_ranges() {
    let text = "Slide one text.\nSlide two text.\nPage A. Page B.";
    let els = vec![
        Element { kind: ElementKind::Slide, span: 0..0, unit: Some(Unit::Slide(1)), parts: None, label: None },
        Element { kind: ElementKind::Paragraph, span: 0..15, unit: Some(Unit::Slide(1)), parts: None, label: None },
        Element { kind: ElementKind::Slide, span: 16..16, unit: Some(Unit::Slide(2)), parts: None, label: None },
        Element { kind: ElementKind::Paragraph, span: 16..31, unit: Some(Unit::Slide(2)), parts: None, label: None },
        Element { kind: ElementKind::Paragraph, span: 32..39, unit: Some(Unit::Page(3)), parts: None, label: None },
        Element { kind: ElementKind::PageBreak, span: 39..39, unit: Some(Unit::Page(4)), parts: None, label: None },
        Element { kind: ElementKind::Paragraph, span: 40..47, unit: Some(Unit::Page(4)), parts: None, label: None },
    ];
    let c = counter();
    let ch = Chunker::new(ChunkerConfig::with_budget(400), &c).unwrap();
    let out: Vec<Chunk> =
        ch.chunks(text, document::Covering::new(text, els.into_iter())).collect::<Result<_>>().unwrap();
    assert_eq!(out.len(), 3);
    assert_eq!(out[0].unit, Some(Unit::Slide(1)));
    assert_eq!(out[1].unit, Some(Unit::Slide(2)));
    assert_eq!(out[2].text(text), "Page A. Page B.");
    assert_eq!(out[2].unit_ref(text), (1, Some("3-4".into())));
}

#[test]
fn small_sections_merge_and_fill() {
    // Many tiny sections: merged rather than one chunk each.
    let mut text = String::new();
    for i in 0..100 {
        text.push_str(&format!("## Version {i}\n\n- fixed bug {i}\n- added feature {i}\n\n"));
    }
    let c = run(&text, &Format::Markdown, 100, counter());
    check_invariants(&text, &c, 100, &counter());
    let total = counter().count(&text).unwrap();
    // At least 60% average fill.
    assert!(c.len() <= total / 60 + 1, "{} chunks for {total} tokens", c.len());
    // Every chunk starts at a heading.
    assert!(c.iter().all(|ch| ch.text(&text).starts_with("## Version")));
}

fn arb_text() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        3 => "[a-zA-Z]{1,12}".prop_map(|s| s + " "),
        1 => Just(". ".to_string()),
        1 => Just("\n".to_string()),
        1 => Just("\r\n\r\n".to_string()),
        1 => Just("\n\n# Heading\n\n".to_string()),
        1 => Just("\n\n- item one\n- item two\n\n".to_string()),
        1 => Just("\n| a | b |\n|---|---|\n| 1 | 2 |\n".to_string()),
        1 => Just("\n```\ncode line();\n\n  more();\n```\n".to_string()),
        1 => Just("中文字符。".to_string()),
        1 => Just("ü🦀é ".to_string()),
        1 => Just("\x0c".to_string()),
        1 => Just("\t".to_string()),
        1 => "[a-z]{30,120}".prop_map(|s| s),
    ];
    proptest::collection::vec(piece, 0..300).prop_map(|v| v.concat())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn budget_never_exceeded(text in arb_text(), budget in 8usize..150, fmt in 0u8..3) {
        let format = match fmt {
            0 => Format::PlainText,
            1 => Format::Markdown,
            _ => Format::Code { language: None },
        };
        let c = run(&text, &format, budget, counter());
        check_invariants(&text, &c, budget, &counter());
        let again = run(&text, &format, budget, counter());
        prop_assert_eq!(&c, &again);
        let p = PrefixCounter(counter());
        let c2 = run(&text, &format, budget, &p);
        check_invariants(&text, &c2, budget, &p);
    }
}
