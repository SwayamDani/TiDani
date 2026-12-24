//! Chunking guarantees: exact tiling, budget, determinism, splitting rules,
//! fallbacks and the Go/Rust/Ruby cases the Python aligner missed.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use code::{
    analyze, chunk_lines, detect_generated, ApproxCounter, ChunkError, CodeFile, FallbackReason, Limits, Options,
    Status, TokenCounter, TokenError,
};
use std::path::Path;
use std::time::Duration;

fn opts(budget: usize) -> Options {
    Options { budget_tokens: budget, ..Options::default() }
}

fn run(name: &str, text: &str, budget: usize) -> CodeFile {
    analyze(Path::new(name), text, &ApproxCounter, &opts(budget)).unwrap()
}

/// The invariants every result must satisfy.
fn check_invariants(text: &str, f: &CodeFile, budget: usize) {
    if text.is_empty() {
        assert!(f.chunks.is_empty());
        return;
    }
    let mut pos = 0;
    for (i, c) in f.chunks.iter().enumerate() {
        assert_eq!(c.ordinal as usize, i);
        assert_eq!(c.span.start, pos, "chunks must be contiguous");
        assert!(c.span.end > c.span.start, "no empty chunk");
        assert!(text.is_char_boundary(c.span.start) && text.is_char_boundary(c.span.end));
        let n = ApproxCounter.count(&c.embed_text(text)).unwrap();
        assert_eq!(n, c.tokens as usize);
        assert!(n <= budget, "chunk {i} has {n} tokens, budget {budget}");
        pos = c.span.end;
    }
    assert_eq!(pos, text.len(), "chunks must cover the file");
    let joined: String = f.chunks.iter().map(|c| &text[c.span.clone()]).collect();
    assert_eq!(joined, text);
}

fn fixtures() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&p).unwrap())
        })
        .collect();
    v.sort();
    v
}

#[test]
fn fixtures_tile_within_budget_and_are_deterministic() {
    for (name, text) in fixtures() {
        for budget in [16, 24, 40, 100, 400] {
            let a = run(&name, &text, budget);
            let b = run(&name, &text, budget);
            check_invariants(&text, &a, budget);
            assert_eq!(a.chunks, b.chunks, "{name} at {budget} is not deterministic");
            assert_eq!(a.symbols, b.symbols);
        }
    }
}

fn python_function(name: &str, statements: usize) -> String {
    let mut s = format!("def {name}(items, limit):\n    \"\"\"Does a lot.\"\"\"\n");
    for i in 0..statements {
        s.push_str(&format!("    value_{i} = compute(items, {i}) + limit\n"));
    }
    s.push_str("    return value_0\n");
    s
}

#[test]
fn oversized_function_splits_at_statements_with_signature_context() {
    let text = format!("import os\n\n\n{}\n\ndef small():\n    return 1\n", python_function("big_one", 120));
    let f = run("m.py", &text, 80);
    check_invariants(&text, &f, 80);
    let big: Vec<_> = f.chunks.iter().filter(|c| c.unit_ref.as_deref() == Some("big_one")).collect();
    assert!(big.len() > 3, "expected several pieces, got {}", big.len());
    for c in &f.chunks {
        assert!(!c.forced_split, "no line here is longer than the budget");
        // Never mid-line.
        assert!(c.span.start == 0 || text.as_bytes()[c.span.start - 1] == b'\n');
    }
    // Every piece after the first carries the signature as context.
    for c in &big[1..] {
        let ctx = c.context.as_deref().unwrap();
        assert!(ctx.starts_with("function big_one: def big_one("), "{ctx}");
    }
    assert!(big[0].context.is_none());
    assert!(text[big[0].span.clone()].contains("def big_one(items, limit):"));
    // The small function after it is not lost.
    assert!(f.chunks.iter().any(|c| text[c.span.clone()].contains("def small")));
}

#[test]
fn small_siblings_are_packed_together() {
    let mut text = String::new();
    for i in 0..30 {
        text.push_str(&format!("def f{i}(x):\n    return x + {i}\n\n\n"));
    }
    let f = run("m.py", &text, 400);
    check_invariants(&text, &f, 400);
    assert_eq!(f.symbols.len(), 30);
    assert!(f.chunks.len() < 10, "{} chunks for 30 tiny functions", f.chunks.len());
    assert_eq!(f.chunks[0].unit_kind, "symbols");
    assert_eq!(f.chunks[0].unit_ref.as_deref(), Some("f0"));
}

#[test]
fn one_chunk_per_symbol_when_symbols_fill_the_budget() {
    let a = python_function("alpha", 10);
    let b = python_function("beta", 10);
    let text = format!("{a}\n\n{b}");
    let budget = ApproxCounter.count(&a).unwrap() + 10;
    let f = run("m.py", &text, budget);
    check_invariants(&text, &f, budget);
    let kinds: Vec<_> = f.chunks.iter().map(|c| (c.unit_kind, c.unit_ref.clone())).collect();
    assert_eq!(kinds, vec![("function", Some("alpha".to_string())), ("function", Some("beta".to_string()))]);
}

#[test]
fn oversized_class_is_opened_and_members_carry_the_class() {
    let mut text = String::from("class Big:\n    \"\"\"A big class.\"\"\"\n\n");
    for i in 0..12 {
        text.push_str(&format!("    def method_{i}(self, x):\n        return self.value + x * {i}\n\n"));
    }
    let f = run("m.py", &text, 60);
    check_invariants(&text, &f, 60);
    assert!(f.chunks.len() > 3);
    let with_ctx =
        f.chunks.iter().filter(|c| c.context.as_deref().is_some_and(|c| c.starts_with("class Big:"))).count();
    assert!(with_ctx >= 2);
    assert!(f.chunks.iter().any(|c| c.unit_ref.as_deref() == Some("Big.method_5") || c.unit_kind == "symbols"));
    // The header with the docstring is in the first chunk.
    assert!(text[f.chunks[0].span.clone()].starts_with("class Big:"));
}

#[test]
fn file_level_code_is_not_lost() {
    let text = "#!/usr/bin/env python3\nimport os\nimport sys\n\nconfig = {'a': 1}\nprint('boot')\n\ndef main():\n    return 0\n\nif __name__ == '__main__':\n    main()\n";
    let f = run("tool", text, 400);
    check_invariants(text, &f, 400);
    let all: String = f.chunks.iter().map(|c| &text[c.span.clone()]).collect();
    assert!(all.contains("print('boot')") && all.contains("main()\n") && all.contains("import sys"));
    // With a tiny budget the remainder becomes its own chunk(s).
    let f = run("tool", text, 16);
    check_invariants(text, &f, 16);
    assert!(f.chunks.iter().any(|c| c.unit_kind == "remainder" && text[c.span.clone()].contains("import os")));
}

#[test]
fn multibyte_text_keeps_exact_spans() {
    let text = "// 日本語のコメント 🎉\npub fn größe_berechnen(数字: u32) -> u32 {\n    let s = \"héllo wörld 🚀🚀🚀\";\n    数字 + s.len() as u32\n}\n\n/// Ünïcode doc\npub fn 二つ目() {}\n";
    for budget in [16, 20, 40, 400] {
        let f = run("u.rs", text, budget);
        check_invariants(text, &f, budget);
        for s in &f.symbols {
            assert!(text[s.span.clone()].contains(&s.name), "{} not in its span", s.name);
            assert!(text[s.leading_start..s.span.end].len() >= s.span.len());
        }
    }
    let f = run("u.rs", text, 400);
    assert_eq!(f.defined_names, ["größe_berechnen", "二つ目"]);
}

#[test]
fn a_single_huge_line_is_cut_at_characters_and_flagged() {
    let long = "x = [".to_string() + &"'日本語🎉', ".repeat(400) + "]\n";
    let text = format!("a = 1\n{long}b = 2\n");
    let f = run("m.py", &text, 50);
    check_invariants(&text, &f, 50);
    assert!(f.chunks.iter().any(|c| c.forced_split));
    assert!(f
        .chunks
        .iter()
        .filter(|c| !c.forced_split)
        .all(|c| c.span.start == 0 || text.as_bytes()[c.span.start - 1] == b'\n'));
}

#[test]
fn syntax_errors_degrade_only_the_affected_region() {
    let text = "fn ok_one() {}\n\nfn broken() {\n    let = ;\n    foo(;\n}\n\nfn ok_two() {}\n";
    let f = run("m.rs", text, 400);
    check_invariants(text, &f, 400);
    assert_eq!(f.status, Status::ParsedWithErrors);
    assert!(f.defined_names.contains(&"ok_one".to_string()));
    assert!(f.defined_names.contains(&"ok_two".to_string()), "{:?}", f.defined_names);
    let f = run("m.rs", text, 16);
    check_invariants(text, &f, 16);
    // An unclosed bracket makes the parser swallow the rest of the file into
    // one error: nothing is lost, but later symbols are not found.
    let swallowed = "def ok_one():\n    return 1\n\ndef broken(:\n    x = = (\n\ndef ok_two():\n    return 2\n";
    let f = run("m.py", swallowed, 30);
    check_invariants(swallowed, &f, 30);
    assert_eq!(f.status, Status::ParsedWithErrors);
    assert!(f.defined_names.contains(&"ok_one".to_string()));
}

#[test]
fn unknown_language_falls_back_to_lines_and_says_so() {
    let text = "Unknown-extension file.\nThe ferry departs at 06:45.\n".repeat(40);
    let f = run("mystery.zzq", &text, 40);
    assert_eq!(f.status, Status::Fallback(FallbackReason::UnknownLanguage));
    assert_eq!(f.language, None);
    assert!(f.symbols.is_empty() && f.defined_names.is_empty());
    check_invariants(&text, &f, 40);
    assert!(f.chunks.len() > 2);
    assert!(f.chunks.iter().all(|c| c.unit_kind == "lines"));
    assert!(f
        .chunks
        .iter()
        .filter(|c| !c.forced_split)
        .all(|c| c.span.start == 0 || text.as_bytes()[c.span.start - 1] == b'\n'));
}

#[test]
fn oversized_files_are_not_parsed() {
    let text = python_function("f", 200);
    let o = Options { budget_tokens: 100, limits: Limits { max_file_bytes: 1000, ..Limits::default() } };
    let f = analyze(Path::new("m.py"), &text, &ApproxCounter, &o).unwrap();
    assert_eq!(f.status, Status::Fallback(FallbackReason::TooLarge));
    assert_eq!(f.language.map(|l| l.name()), Some("python"));
    check_invariants(&text, &f, 100);
}

#[test]
fn parse_timeout_falls_back() {
    let mut text = String::new();
    for i in 0..20_000 {
        text.push_str(&format!("def f{i}(a, b):\n    return [a, b, {i}]\n\n"));
    }
    let o = Options { budget_tokens: 400, limits: Limits { max_file_bytes: 64 << 20, parse_timeout: Duration::ZERO } };
    let f = analyze(Path::new("big.py"), &text, &ApproxCounter, &o).unwrap();
    assert_eq!(f.status, Status::Fallback(FallbackReason::ParseTimeout));
    check_invariants(&text, &f, 400);
}

#[test]
fn generated_and_minified_hints() {
    let g = detect_generated("// Code generated by protoc-gen-go. DO NOT EDIT.\npackage x\n");
    assert!(g.marker.is_some() && g.is_suspect());
    let min = format!("var a=1;{}\n", "function f(){return 1};".repeat(500));
    let m = detect_generated(&min);
    assert!(m.looks_minified && m.marker.is_none());
    let plain = detect_generated("fn main() {\n    println!(\"hi\");\n}\n");
    assert!(!plain.is_suspect());
    let f = run("a.go", "// Code generated by x. DO NOT EDIT.\npackage a\n", 400);
    assert!(f.generated.marker.is_some());
}

#[test]
fn budget_and_counter_errors() {
    assert_eq!(
        analyze(Path::new("a.py"), "x = 1\n", &ApproxCounter, &opts(4)).unwrap_err(),
        ChunkError::BudgetTooSmall(4)
    );
    struct Failing;
    impl TokenCounter for Failing {
        fn count(&self, _: &str) -> Result<usize, TokenError> {
            Err(TokenError("boom".into()))
        }
    }
    let e = analyze(Path::new("a.py"), "x = 1\n", &Failing, &opts(400)).unwrap_err();
    assert!(matches!(e, ChunkError::Token(_)));
    assert!(chunk_lines("", &ApproxCounter, 100).unwrap().is_empty());
}

/// Counts bytes, so the budget bites on the text alone and joins are not
/// additive in the tokenizer sense (context line included in the count).
struct ByteCounter;
impl TokenCounter for ByteCounter {
    fn count(&self, t: &str) -> Result<usize, TokenError> {
        Ok(t.len())
    }
}

#[test]
fn budget_holds_for_another_counter() {
    let text = python_function("big_one", 60);
    let f = analyze(Path::new("m.py"), &text, &ByteCounter, &opts(300)).unwrap();
    let mut pos = 0;
    for c in &f.chunks {
        assert_eq!(c.span.start, pos);
        pos = c.span.end;
        assert!(c.embed_text(&text).len() <= 300);
    }
    assert_eq!(pos, text.len());
}

// The cases from the aligner eval corpus that scored 0
// with the Python aligner: .go and .rs went to the text pipeline and .rb was
// not indexed at all, because the extension map of its code pipeline knew
// only py, js, ts, tsx, java, c, cpp and h.

fn find<'a>(f: &'a CodeFile, text: &'a str, needle: &str) -> Vec<&'a code::CodeChunk> {
    f.chunks.iter().filter(|c| text[c.span.clone()].contains(needle)).collect()
}

#[test]
fn eval_seed_go_file() {
    let text = "package main\n\nimport \"net/http\"\n\n// HandleTapirWebhook receives callbacks from the Tapir billing provider\nfunc HandleTapirWebhook(w http.ResponseWriter, r *http.Request) {\n\tw.WriteHeader(204)\n}\n";
    let f = run("webhook.go", text, 400);
    check_invariants(text, &f, 400);
    assert_eq!(f.defined_names, ["HandleTapirWebhook"]);
    assert_eq!(f.symbols[0].kind.as_str(), "function");
    assert_eq!(find(&f, text, "HandleTapirWebhook").len(), 1);
}

#[test]
fn eval_seed_rust_file() {
    let text = "/// Computes the checksum of a Platypus packet.\npub fn platypus_checksum(data: &[u8]) -> u32 { data.iter().map(|b| *b as u32).sum() }\n";
    let f = run("lib.rs", text, 400);
    check_invariants(text, &f, 400);
    assert_eq!(f.defined_names, ["platypus_checksum"]);
    assert_eq!(f.symbols[0].doc.as_deref(), Some("Computes the checksum of a Platypus packet."));
}

#[test]
fn eval_generated_go_rust_ruby_modules() {
    // Shapes produced by the eval corpus generator.
    let go = "package util\n\nconst CLICKFEX_LIMIT = 900\n\n// HandleClickfexGexkork checks a purchase placed twice.\nfunc HandleClickfexGexkork(items []int) int {\n\tn := 0\n\tfor _, it := range items {\n\t\tif it > 0 && n < CLICKFEX_LIMIT {\n\t\t\tn++\n\t\t}\n\t}\n\treturn n\n}\n\nconst WEANDCUL_LIMIT = 1\n\n// CheckWeandculMindneark forgets items.\nfunc CheckWeandculMindneark(items []int) int {\n\treturn 0\n}\n";
    let rust = "pub const MULVOM_LIMIT: usize = 3;\n\n/// Runs the export.\npub fn build_mulvom_duxcourk(items: &[i64]) -> usize {\n    items.iter().filter(|x| **x > 0).take(MULVOM_LIMIT as usize).count()\n}\n\npub const VAXVOUND_LIMIT: usize = 10;\n\n/// Checks a number with the Luhn algorithm.\npub fn resolve_vaxvound_quoulcom(items: &[i64]) -> usize {\n    0\n}\n";
    let ruby = "REMREAS_LIMIT = 1024\n\n# Formats a byte count.\ndef resolve_remreas_hourkclean(items, limit = REMREAS_LIMIT)\n  items.first(limit).compact\nend\n\nRUTHDUM_LIMIT = 12\n\n# Assigns a ticket.\ndef resolve_ruthdum_quorbrend(items, limit = RUTHDUM_LIMIT)\n  items.first(limit).compact\nend\n";
    let cases: [(&str, &str, &[&str], &str); 3] = [
        (
            "module.go",
            go,
            &["HandleClickfexGexkork", "CheckWeandculMindneark", "CLICKFEX_LIMIT", "WEANDCUL_LIMIT"],
            "CLICKFEX_LIMIT = 900",
        ),
        (
            "module.rs",
            rust,
            &["build_mulvom_duxcourk", "resolve_vaxvound_quoulcom", "MULVOM_LIMIT", "VAXVOUND_LIMIT"],
            "MULVOM_LIMIT: usize = 3",
        ),
        (
            "module.rb",
            ruby,
            &["resolve_remreas_hourkclean", "resolve_ruthdum_quorbrend", "REMREAS_LIMIT", "RUTHDUM_LIMIT"],
            "REMREAS_LIMIT = 1024",
        ),
    ];
    for (name, text, names, definition) in cases {
        for budget in [30, 60, 400] {
            let f = run(name, text, budget);
            assert_eq!(f.status, Status::Parsed, "{name}");
            check_invariants(text, &f, budget);
            for n in names {
                assert!(f.defined_names.contains(&n.to_string()), "{name}: {n} missing from {:?}", f.defined_names);
            }
            // The answer to "what is the limit used by X" is in some chunk.
            assert!(!find(&f, text, definition).is_empty(), "{name} at {budget}: {definition} not indexed");
        }
    }
}
