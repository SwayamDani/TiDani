//! Lifecycle tests (RFC 0002 §4, §11 phase 1): after every operation a query
//! returns current text or nothing.

mod common;
use common::*;
use index::*;
use std::sync::atomic::Ordering;

#[test]
fn replace_serves_only_new_content() {
    let e = Env::new();
    let id = e.index("notes/a.md", "alpha budget review\n\nsecond paragraph about llamas", 0);
    assert_eq!(e.paths_for("alpha", 0), ["notes/a.md"]);
    let id2 = e.index("notes/a.md", "gamma forecast\n\nsecond paragraph about llamas", 0);
    assert_eq!(id, id2, "same ledger row");
    assert!(e.search("alpha", 0).is_empty(), "old text must be gone");
    assert_eq!(e.search("gamma", 0).len(), 1);
    assert_eq!(e.search("llamas", 0).len(), 1, "unchanged paragraph kept once");
    let r = e.idx.reader().unwrap();
    let hit = r.keyword_search("gamma", 0, 1).unwrap()[0];
    assert_eq!(r.read_chunk(hit.chunk_id, 0, &FsSource).unwrap(), ReadOutcome::Text("gamma forecast".into()));
    drop(r);
    check_consistency(&e.db_path());
}

#[test]
fn unchanged_paragraph_keeps_its_text_row_and_slot() {
    let e = Env::new();
    e.index("a.md", "one two\n\nkeep this paragraph", 0);
    let c = common::open_db(e.db_path());
    let before: (i64, i64) = c
        .query_row("SELECT t.text_id, t.slot FROM texts t JOIN chunks c USING (text_id) WHERE c.ordinal = 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    e.index("a.md", "three four\n\nkeep this paragraph", 0);
    let after: (i64, i64) = c
        .query_row("SELECT t.text_id, t.slot FROM texts t JOIN chunks c USING (text_id) WHERE c.ordinal = 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(before, after);
    // The freed slot of "one two" is reused by the next new text.
    let free: Vec<i64> = c
        .prepare("SELECT slot FROM free_slots")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(free.len(), 1);
    e.index("b.md", "brand new words", 0);
    let reused: i64 = c.query_row("SELECT slot FROM texts ORDER BY text_id DESC LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(reused, free[0]);
    check_consistency(&e.db_path());
}

#[test]
fn delete_removes_everything() {
    let e = Env::new();
    let a = e.index("a.md", "zebra stripes\n\nsavanna", 0);
    e.index("b.md", "savanna", 0);
    assert!(e.idx.writer().delete_file(a).unwrap());
    assert!(e.search("zebra", 0).is_empty());
    assert_eq!(e.paths_for("savanna", 0), ["b.md"], "shared text survives through the other file");
    let r = e.idx.reader().unwrap();
    assert!(r.file(a).unwrap().is_none());
    assert_eq!(r.ledger_counts().unwrap().indexed, 1);
    drop(r);
    assert!(!e.idx.writer().delete_file(a).unwrap(), "second delete is a no-op");
    check_consistency(&e.db_path());
}

#[test]
fn rename_moves_without_reindexing() {
    let e = Env::new();
    let id = e.index("old/name.md", "quokka habitat\n\nrottnest island", 0);
    let calls = e.tok.calls.load(Ordering::SeqCst);
    std::fs::create_dir_all(e.root.join("new")).unwrap();
    std::fs::rename(e.root.join("old/name.md"), e.root.join("new/name.md")).unwrap();
    // The watcher or reconciliation finds the new path; the content hash
    // identifies it as a known file.
    let hash = content_hash(&std::fs::read(e.root.join("new/name.md")).unwrap());
    let known = e.idx.reader().unwrap().files_with_content(&hash).unwrap();
    assert_eq!(known.len(), 1);
    e.idx.writer().rename_file(known[0].file_id, e.src, "new/name.md").unwrap();
    assert_eq!(e.tok.calls.load(Ordering::SeqCst), calls, "rename must not tokenize");
    assert_eq!(e.paths_for("quokka", 0), ["new/name.md"]);
    let r = e.idx.reader().unwrap();
    let hit = r.keyword_search("rottnest", 0, 1).unwrap()[0];
    assert_eq!(r.read_chunk(hit.chunk_id, 0, &FsSource).unwrap(), ReadOutcome::Text("rottnest island".into()));
    assert_eq!(r.file(id).unwrap().unwrap().rel_path, "new/name.md");
    drop(r);
    check_consistency(&e.db_path());
}

#[test]
fn atomic_save_rename_over_existing_file() {
    let e = Env::new();
    let target = e.index("doc.md", "old version text", 0);
    let tmp = e.index(".doc.md.tmp", "new version text", 0);
    std::fs::rename(e.root.join(".doc.md.tmp"), e.root.join("doc.md")).unwrap();
    e.idx.writer().rename_file(tmp, e.src, "doc.md").unwrap();
    let r = e.idx.reader().unwrap();
    assert!(r.file(target).unwrap().is_none());
    assert_eq!(r.file_by_path(e.src, "doc.md").unwrap().unwrap().file_id, tmp);
    drop(r);
    assert!(e.search("old", 0).is_empty());
    assert_eq!(e.paths_for("new", 0), ["doc.md"]);
    check_consistency(&e.db_path());
}

#[test]
fn edited_file_is_never_served_stale() {
    let e = Env::new();
    e.index("a.txt", "the original passage", 0);
    let r = e.idx.reader().unwrap();
    let hit = r.keyword_search("original", 0, 1).unwrap()[0];
    // Same size, different bytes, mtime put back: only the text hash notices.
    let p = e.root.join("a.txt");
    let st = std::fs::metadata(&p).unwrap().modified().unwrap();
    std::fs::write(&p, "the modified passage").unwrap();
    std::fs::File::options().write(true).open(&p).unwrap().set_modified(st).unwrap();
    assert_eq!(stat_path(&p).unwrap().size, "the original passage".len() as u64);
    assert!(matches!(r.read_chunk(hit.chunk_id, 0, &FsSource).unwrap(), ReadOutcome::Stale { .. }));
    // A size change is caught by the stat check before any read.
    std::fs::write(&p, "much longer replacement text").unwrap();
    assert!(matches!(r.read_chunk(hit.chunk_id, 0, &FsSource).unwrap(), ReadOutcome::Stale { .. }));
    std::fs::remove_file(&p).unwrap();
    let out = r.read_chunk(hit.chunk_id, 0, &FsSource).unwrap();
    let ReadOutcome::Stale { file_id } = out else { panic!("{out:?}") };
    drop(r);
    // The caller marks it; reconciliation then reports it changed.
    e.idx.writer().mark_stale(file_id).unwrap();
    let r = e.idx.reader().unwrap();
    assert_eq!(r.ledger_counts().unwrap().stale, 1);
    let rec = r.file(file_id).unwrap().unwrap();
    let mut changes = Vec::new();
    r.reconcile(e.src, [Listed { rel_path: "a.txt".into(), stat: rec.stat }], |c| changes.push(c)).unwrap();
    assert!(matches!(changes[0], Change::Changed { .. }), "{changes:?}");
}

#[test]
fn converted_text_is_stored_and_verified() {
    let e = Env::new();
    // A "PDF": the file's bytes are not the text; the converted text is stored.
    let pdf = e.root.join("report.pdf");
    std::fs::write(&pdf, b"%PDF-1.7 binary stuff").unwrap();
    let text = "Revenue grew in the third quarter.\n\nMargins narrowed.";
    let mut u = update_for(e.src, "report.pdf", text, stat_path(&pdf).unwrap(), 0, true);
    u.content_hash = content_hash(&std::fs::read(&pdf).unwrap());
    u.chunks[0].unit_kind = 1;
    u.chunks[0].unit_ref = Some("page 1".into());
    let p = e.idx.prepare(u, text).unwrap();
    e.idx.writer().index_file(&p).unwrap();
    let r = e.idx.reader().unwrap();
    let hit = r.keyword_search("margins", 0, 1).unwrap()[0];
    assert_eq!(r.read_chunk(hit.chunk_id, 0, &FsSource).unwrap(), ReadOutcome::Text("Margins narrowed.".into()));
    let loc = r.chunk_location(r.keyword_search("revenue", 0, 1).unwrap()[0].chunk_id, 0).unwrap().unwrap();
    assert_eq!(loc.unit_ref.as_deref(), Some("page 1"));
    assert!(loc.stored_text);
    std::fs::write(&pdf, b"%PDF-1.7 a different file").unwrap();
    assert!(matches!(r.read_chunk(hit.chunk_id, 0, &FsSource).unwrap(), ReadOutcome::Stale { .. }));
    drop(r);
    check_consistency(&e.db_path());
}

#[test]
fn duplicate_files_share_one_text_and_levels_still_apply() {
    let e = Env::new();
    e.index("secret/plan.md", "merger with acme corp", 5);
    e.index("public/copy.md", "merger with acme corp", 1);
    let c = common::open_db(e.db_path());
    let texts: i64 = c.query_row("SELECT count(*) FROM texts", [], |r| r.get(0)).unwrap();
    assert_eq!(texts, 1);
    assert_eq!(e.paths_for("acme", 9), ["secret/plan.md"], "oldest visible chunk represents the text");
    assert_eq!(e.paths_for("acme", 1), ["public/copy.md"]);
    assert!(e.search("acme", 0).is_empty());
    let r = e.idx.reader().unwrap();
    let hit = r.keyword_search("acme", 9, 1).unwrap()[0];
    assert_eq!(r.chunks_of_text(hit.text_id, 9).unwrap().len(), 2);
    assert!(r.chunk_location(hit.chunk_id, 1).unwrap().is_none(), "location is level-checked too");
    drop(r);
    check_consistency(&e.db_path());
}

#[test]
fn level_filter_is_inside_the_ranking() {
    let e = Env::new();
    // Twenty strong matches above the caller's level, one weak one at it.
    for i in 0..20 {
        e.index(&format!("hi/{i}.md"), &format!("kangaroo kangaroo marsupial {i}"), 7);
    }
    e.index("lo.md", "a kangaroo appears briefly in this much longer passage about many other things entirely", 2);
    let hits = e.paths_for("kangaroo marsupial", 2);
    assert_eq!(hits, ["lo.md"], "the visible match must not be crowded out by invisible ones");
    assert_eq!(e.search("kangaroo marsupial", 7).len(), 10);
}

#[test]
fn bm25_prefers_rare_terms_and_short_chunks() {
    let e = Env::new();
    for i in 0..30 {
        e.index(&format!("common/{i}.md"), &format!("common words everywhere document {i}"), 0);
    }
    e.index("rare.md", "common words and one axolotl", 0);
    e.index("short.md", "wombat burrow", 0);
    e.index(
        "long.md",
        "wombat burrow is described here along with a great many additional unrelated words padding this out",
        0,
    );
    assert_eq!(e.paths_for("common axolotl", 0)[0], "rare.md");
    assert_eq!(e.paths_for("wombat", 0), ["short.md", "long.md"]);
    // Prefix query.
    assert_eq!(e.paths_for("axol*", 0), ["rare.md"]);
}

#[test]
fn phrase_search_verifies_against_text() {
    let e = Env::new();
    e.index("a.md", "the budget review is due friday", 0);
    e.index("b.md", "review the budget before friday", 0);
    e.index("c.md", "budget review again", 0);
    let r = e.idx.reader().unwrap();
    let fetch = &mut |loc: &ChunkLocation| {
        let bytes = std::fs::read(e.root.join(&loc.rel_path)).ok()?;
        String::from_utf8(bytes.get(loc.start..loc.end)?.to_vec()).ok()
    };
    let res = r.phrase_search("budget review", 0, 10, 100, fetch).unwrap();
    let mut paths: Vec<String> =
        res.hits.iter().map(|h| r.chunk_location(h.chunk_id, 0).unwrap().unwrap().rel_path).collect();
    paths.sort();
    assert_eq!(paths, ["a.md", "c.md"]);
    assert_eq!(res.rejected, 1);
    // A changed file is reported stale, not matched.
    std::fs::write(e.root.join("c.md"), "budget review AGAIN").unwrap();
    let res = r.phrase_search("budget review", 0, 10, 100, fetch).unwrap();
    assert_eq!(res.hits.len(), 1);
    assert_eq!(res.stale.len(), 1);
}

#[test]
fn phrase_search_finds_phrases_made_only_of_stop_words() {
    let e = Env::new();
    e.index("a.md", "we take it as is for now", 0);
    e.index("b.md", "as the matter is settled", 0);
    e.index("c.md", "budget review", 0);
    let r = e.idx.reader().unwrap();
    let fetch = &mut |loc: &ChunkLocation| {
        let bytes = std::fs::read(e.root.join(&loc.rel_path)).ok()?;
        String::from_utf8(bytes.get(loc.start..loc.end)?.to_vec()).ok()
    };
    let paths = |res: &PhraseResult| -> Vec<String> {
        res.hits.iter().map(|h| r.chunk_location(h.chunk_id, 0).unwrap().unwrap().rel_path).collect()
    };
    let res = r.phrase_search("as is", 0, 10, 100, fetch).unwrap();
    assert_eq!(paths(&res), ["a.md"]);
    assert!(!res.truncated);
    // The scan is capped by max_candidates and says so.
    let res = r.phrase_search("as is", 0, 10, 2, fetch).unwrap();
    assert!(res.truncated);
    assert!(res.hits.len() + res.rejected <= 2);
}

#[test]
fn ledger_states_counts_and_paging() {
    let e = Env::new();
    for i in 0..5 {
        e.index(&format!("ok{i}.md"), "fine text", 0);
    }
    let mut w = e.idx.writer();
    let st = FileStat { size: 10, mtime_ns: 1 };
    w.record_outcome(e.src, "big.log", st, None, &Outcome::Skipped("too_large".into())).unwrap();
    w.record_outcome(e.src, "bad.pdf", st, None, &Outcome::Failed("pdfium: bad xref".into())).unwrap();
    drop(w);
    // A previously indexed file that now fails loses its chunks.
    let (_, _) = e.write_file("ok0.md", "changed", 0);
    e.idx.writer().record_outcome(e.src, "ok0.md", st, None, &Outcome::Failed("converter crashed".into())).unwrap();
    let r = e.idx.reader().unwrap();
    assert_eq!(r.ledger_counts().unwrap(), LedgerCounts { indexed: 4, skipped: 1, failed: 2, stale: 0 });
    let failed = r.ledger_page(Some(Status::Failed), 0, 10).unwrap();
    assert_eq!(failed.len(), 2);
    assert!(failed.iter().any(|f| f.reason.as_deref() == Some("converter crashed")));
    let p1 = r.ledger_page(None, 0, 3).unwrap();
    let p2 = r.ledger_page(None, p1.last().unwrap().file_id, 3).unwrap();
    let p3 = r.ledger_page(None, p2.last().unwrap().file_id, 3).unwrap();
    assert_eq!((p1.len(), p2.len(), p3.len()), (3, 3, 1));
    drop(r);
    assert_eq!(e.search("fine", 0).len(), 1, "duplicates collapse to one hit");
    check_consistency(&e.db_path());
}

#[test]
fn reconcile_classifies_without_reading() {
    let e = Env::new();
    let keep = e.index("a/keep.md", "k", 0);
    let edit = e.index("a/edit.md", "e", 0);
    let gone = e.index("b/gone.md", "g", 0);
    let r = e.idx.reader().unwrap();
    let keep_stat = r.file(keep).unwrap().unwrap().stat;
    let mut edit_stat = r.file(edit).unwrap().unwrap().stat;
    edit_stat.mtime_ns += 1;
    let listing = vec![
        Listed { rel_path: "a/edit.md".into(), stat: edit_stat },
        Listed { rel_path: "a/keep.md".into(), stat: keep_stat },
        Listed { rel_path: "c/new.md".into(), stat: FileStat { size: 3, mtime_ns: 3 } },
    ];
    let mut seen = Vec::new();
    let sum = r.reconcile(e.src, listing, |c| seen.push(c)).unwrap();
    assert_eq!(sum, ReconcileSummary { new: 1, changed: 1, unchanged: 1, gone: 1 });
    assert_eq!(
        seen,
        vec![
            Change::Changed { file_id: edit, rel_path: "a/edit.md".into(), stat: edit_stat },
            Change::Unchanged { file_id: keep },
            Change::Gone { file_id: gone, rel_path: "b/gone.md".into() },
            Change::New { rel_path: "c/new.md".into(), stat: FileStat { size: 3, mtime_ns: 3 } },
        ]
    );
    let unsorted =
        vec![Listed { rel_path: "b".into(), stat: keep_stat }, Listed { rel_path: "a".into(), stat: keep_stat }];
    assert!(matches!(r.reconcile(e.src, unsorted, |_| {}), Err(Error::Invalid(_))));
}

#[test]
fn term_band_tracks_inserts_and_deletes() {
    let e = Env::new();
    let a = e.index("a.md", "platypus venom\n\nplatypus bill", 1);
    e.index("b.md", "platypus", 3);
    let r = e.idx.reader().unwrap();
    let df = r.band_df("platypus").unwrap();
    assert_eq!(df.into_iter().collect::<Vec<_>>(), [(1, 2), (3, 1)]);
    assert!(r.band_changes().unwrap() >= 3);
    drop(r);
    let stats = e.idx.refresh_term_band(10, 2, &|_| true).unwrap();
    assert!(stats.rows >= 4);
    let r = e.idx.reader().unwrap();
    assert_eq!(r.band_changes().unwrap(), 0);
    let tok = SimpleTokenizer;
    let h = tok.term_hash("platypus");
    let mut rows = Vec::new();
    r.term_band_rows(|t, b, n| {
        if t == h {
            rows.push((b, n))
        }
    })
    .unwrap();
    rows.sort();
    assert_eq!(rows, [(1, 2), (3, 1)]);
    let mut streamed = Vec::new();
    r.scan_band_terms(10, &|t| t == "platypus", |t, b, n| streamed.push((t, b, n))).unwrap();
    assert_eq!(streamed, [(h, 1, 2), (h, 3, 1)]);
    drop(r);
    e.idx.writer().delete_file(a).unwrap();
    let r = e.idx.reader().unwrap();
    assert_eq!(r.band_df("platypus").unwrap().into_iter().collect::<Vec<_>>(), [(3, 1)]);
    assert!(r.band_df("venom").unwrap().is_empty());
    drop(r);
    // Discriminative selection: max_df excludes common terms.
    e.idx.refresh_term_band(0, 100, &|_| true).unwrap();
    let mut n = 0;
    e.idx.reader().unwrap().term_band_rows(|_, _, _| n += 1).unwrap();
    assert_eq!(n, 0);
    check_consistency(&e.db_path());
}

#[test]
fn incompatible_index_is_refused() {
    struct Other;
    impl Tokenizer for Other {
        fn version(&self) -> &str {
            "other-9"
        }
        fn tokenize(&self, _: &str, _: &mut dyn FnMut(&str)) {}
    }
    let e = Env::new();
    let path = e.db_path();
    let err = Index::open(&path, std::sync::Arc::new(Other), Options { key: test_key(), ..Options::default() })
        .err()
        .unwrap();
    assert!(matches!(err, Error::Incompatible { what: "tokenizer_version", .. }), "{err}");
}

#[test]
fn compaction_returns_space_after_deletes() {
    let e = Env::new();
    let mut ids = Vec::new();
    for i in 0..200 {
        // Words unique to each file, letters only so they are not split.
        let word = |mut n: usize| {
            let mut w = String::from("q");
            while n > 0 {
                w.push((b'a' + (n % 26) as u8) as char);
                n /= 26;
            }
            w
        };
        let text: String = (0..60).map(|j| word(i * 100 + j + 1) + " ").collect();
        ids.push(e.index(&format!("f{i}.md"), &text, 0));
    }
    e.idx.writer().compact(Compaction::Full).unwrap();
    let before = e.idx.reader().unwrap().size_report().unwrap();
    for id in &ids[..100] {
        e.idx.writer().delete_file(*id).unwrap();
    }
    e.idx.writer().compact(Compaction::Full).unwrap();
    let after = e.idx.reader().unwrap().size_report().unwrap();
    assert!(after.file_bytes < before.file_bytes, "{} -> {}", before.file_bytes, after.file_bytes);
    assert!(after.part("keyword") < before.part("keyword") * 7 / 10, "{:?} -> {:?}", before.parts, after.parts);
    check_consistency(&e.db_path());
}

#[test]
fn size_report_counts_a_shared_doc_text_row_once() {
    let e = Env::new();
    let text = "Revenue grew in the third quarter.\n\nMargins narrowed.";
    for name in ["a.pdf", "b.pdf", "c.pdf"] {
        let f = e.root.join(name);
        std::fs::write(&f, format!("%PDF-1.7 {name}")).unwrap();
        let mut u = update_for(e.src, name, text, stat_path(&f).unwrap(), 0, true);
        u.content_hash = content_hash(&std::fs::read(&f).unwrap());
        let p = e.idx.prepare(u, text).unwrap();
        e.idx.writer().index_file(&p).unwrap();
    }
    let c = common::open_db(e.db_path());
    let rows: i64 = c.query_row("SELECT count(*) FROM doc_text", [], |r| r.get(0)).unwrap();
    assert_eq!(rows, 1, "identical converted text is stored once");
    let stored: i64 = c.query_row("SELECT length(zstd) FROM doc_text", [], |r| r.get(0)).unwrap();
    // c.pdf is in one class, a.pdf and b.pdf in another: the class sums still add up to the one row.
    let classify = |p: &str| if p.starts_with('c') { "x".to_string() } else { "y".to_string() };
    let r = e.idx.reader().unwrap().size_report_by_class(&classify).unwrap();
    let sum: u64 = r.classes.values().map(|c| c.doc_text_bytes).sum();
    assert_eq!(sum, stored as u64, "{:?}", r.classes);
}

#[test]
fn size_report_splits_by_class() {
    let e = Env::new();
    for i in 0..4 {
        e.index(&format!("n{i}.md"), &format!("alpha{i} beta gamma delta epsilon zeta eta theta"), 0);
    }
    e.index("code.rs", "fn main alpha_unique omega_unique sigma_unique", 0);
    let classify = |p: &str| if p.ends_with(".rs") { "code".to_string() } else { "markdown".to_string() };
    let r = e.idx.reader().unwrap().size_report_by_class(&classify).unwrap();
    assert_eq!(r.classes.len(), 2, "{:?}", r.classes);
    assert_eq!(r.classes["markdown"].files, 4);
    assert_eq!(r.classes["code"].files, 1);
    let chunks: u64 = r.classes.values().map(|c| c.chunks).sum();
    assert_eq!(chunks, r.chunks);
    assert!(r.classes["markdown"].est_index_bytes > r.classes["code"].est_index_bytes);
    let est: u64 = r.classes.values().map(|c| c.est_index_bytes).sum();
    let per_chunk: u64 = ["keyword", "texts", "chunks", "term_band"].iter().map(|p| r.part(p)).sum();
    let doc: u64 = r.classes.values().map(|c| c.doc_text_bytes).sum();
    assert!(est <= per_chunk + doc);
    assert!(est + 4 >= per_chunk, "{est} vs {per_chunk}");
    // The plain report leaves the breakdown empty.
    assert!(e.idx.reader().unwrap().size_report().unwrap().classes.is_empty());
}

#[test]
fn function_words_are_not_stored_but_still_count_for_length() {
    let e = Env::new();
    e.index("a.md", "the quarterly budget of the team is due", 0);
    e.index("b.md", "budget", 0);
    let r = e.idx.reader().unwrap();
    // Not stored: no posting list, so no document frequency.
    assert_eq!(r.doc_frequency("the").unwrap(), 0);
    assert_eq!(r.doc_frequency("budget").unwrap(), 2);
    // A stop word in the query is ignored, not required: "the budget" finds both files.
    let hits = r.keyword_search("the budget", 0, 10).unwrap();
    assert_eq!(hits.len(), 2);
    // A query made only of stop words finds nothing in the keyword index.
    assert!(r.keyword_search("the of is", 0, 10).unwrap().is_empty());
    // Length normalisation still sees the full text: the one-word chunk outranks the long one.
    assert!(hits[0].score > hits[1].score);
}
