//! The vector index: slots, levels with deduplication, the mask, model
//! identity, rollback, and search against a brute-force reference.

mod common;
use common::vec::*;
use common::*;
use index::vectors::level_code;
use index::*;
use std::sync::Arc;

fn env(int8: bool) -> Env {
    Env::with_options(opts(int8))
}

fn text_from_disk(e: &Env) -> impl Fn(&ChunkRow) -> String + '_ {
    move |c: &ChunkRow| {
        let t = std::fs::read_to_string(e.root.join(&c.rel_path)).unwrap();
        t[c.start..c.end].to_string()
    }
}

fn index_v(e: &Env, rel: &str, text: &str, level: i64) -> FileId {
    let (u, t) = e.write_file(rel, text, level);
    index_with_vectors(&e.idx, u, &t).unwrap()
}

fn live(e: &Env) -> Vec<Live> {
    live_texts(&e.db_path(), &text_from_disk(e))
}

fn slots(e: &Env) -> Vec<i64> {
    let c = common::open_db(e.db_path());
    let mut s = c.prepare("SELECT slot FROM texts ORDER BY slot").unwrap();
    let v = s.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    v
}

#[test]
fn slots_are_reused_after_delete() {
    let e = env(true);
    let a = index_v(&e, "a.md", "alpha one\n\nalpha two\n\nalpha three", 0);
    assert_eq!(slots(&e), vec![0, 1, 2]);
    assert!(e.idx.writer().delete_file(a).unwrap());
    assert_eq!(slots(&e), Vec::<i64>::new());
    index_v(&e, "b.md", "beta one\n\nbeta two", 0);
    assert_eq!(slots(&e), vec![0, 1], "freed slots are reused lowest first");
    index_v(&e, "c.md", "gamma one\n\ngamma two", 0);
    assert_eq!(slots(&e), vec![0, 1, 2, 3]);
    let l = live(&e);
    assert_eq!(l.len(), 4);
    check_vectors(&e.idx, &l);
    assert_search_matches(&e.idx, &l, true, 3);
    check_consistency(&e.db_path());
}

#[test]
fn replacing_a_file_keeps_unchanged_texts_and_frees_the_rest() {
    let e = env(false);
    index_v(&e, "a.md", "kept\n\nold one\n\nold two", 0);
    let before = live(&e);
    let kept = before.iter().find(|l| l.text == "kept").unwrap().text_id;
    index_v(&e, "a.md", "kept\n\nnew one", 0);
    let after = live(&e);
    assert_eq!(after.len(), 2);
    assert!(after.iter().any(|l| l.text_id == kept));
    // The two old slots are free only after the commit, so the new text
    // took a fresh slot; the next file reuses the freed ones.
    assert_eq!(slots(&e), vec![0, 3]);
    index_v(&e, "b.md", "other one\n\nother two", 0);
    assert_eq!(slots(&e), vec![0, 1, 2, 3]);
    check_vectors(&e.idx, &live(&e));
    check_consistency(&e.db_path());
}

#[test]
fn duplicate_text_takes_the_lowest_level() {
    let e = env(true);
    let shared = "the shared paragraph";
    let hi = index_v(&e, "hi.md", &format!("{shared}\n\nonly high"), 5);
    let lo = index_v(&e, "lo.md", &format!("{shared}\n\nonly low"), 2);
    let q = vec_of(shared);
    let shared_id = live(&e).iter().find(|l| l.text == shared).unwrap().text_id;
    let find = |level: i64| -> Option<i64> {
        e.idx
            .reader()
            .unwrap()
            .vector_search(&q, level, 10, 0)
            .unwrap()
            .into_iter()
            .find(|h| h.text_id == shared_id)
            .map(|h| h.chunk_id)
    };
    let level_of = || e.idx.reader().unwrap().vector_record(shared_id).unwrap().unwrap().1;
    assert_eq!(level_of(), level_code(2));
    assert!(find(1).is_none());
    assert!(find(2).is_some());
    // Deleting the low copy raises the slot to the remaining level.
    e.idx.writer().delete_file(lo).unwrap();
    assert_eq!(level_of(), level_code(5));
    assert!(find(4).is_none(), "level 4 must not see a level-5 text");
    assert!(find(5).is_some());
    // Re-indexing the high file at a lower level lowers it.
    index_v(&e, "hi.md", &format!("{shared}\n\nonly high"), 1);
    assert_eq!(level_of(), level_code(1));
    assert!(find(1).is_some());
    // A third copy at level 0 wins; deleting it restores level 1.
    let zero = index_v(&e, "zero.md", shared, 0);
    assert_eq!(level_of(), level_code(0));
    e.idx.writer().delete_file(zero).unwrap();
    assert_eq!(level_of(), level_code(1));
    let _ = hi;
    let l = live(&e);
    check_vectors(&e.idx, &l);
    assert_search_matches(&e.idx, &l, true, 3);
    check_consistency(&e.db_path());
}

#[test]
fn rename_and_outcomes_keep_vectors_right() {
    let e = env(false);
    let a = index_v(&e, "a.md", "one\n\ntwo\n\nthree", 1);
    index_v(&e, "b.md", "two\n\nfour", 3);
    e.idx.writer().rename_file(a, e.src, "moved.md").unwrap();
    std::fs::rename(e.root.join("a.md"), e.root.join("moved.md")).unwrap();
    check_vectors(&e.idx, &live(&e));
    // A file that fails conversion loses its chunks; its texts go.
    let st = stat_path(&e.root.join("b.md")).unwrap();
    e.idx.writer().record_outcome(e.src, "b.md", st, None, &Outcome::Failed("x".into())).unwrap();
    let l = live(&e);
    assert_eq!(l.len(), 3);
    check_vectors(&e.idx, &l);
    assert_search_matches(&e.idx, &l, false, 2);
    check_consistency(&e.db_path());
}

#[test]
fn a_new_text_needs_a_vector() {
    let e = env(false);
    index_v(&e, "a.md", "known\n\nalso known", 0);
    let (u, t) = e.write_file("b.md", "known\n\nfresh", 0);
    let p = e.idx.prepare(u.clone(), &t).unwrap();
    assert_eq!(e.idx.chunks_needing_vectors(&p).unwrap(), vec![1]);
    let err = e.idx.writer().index_file(&p).unwrap_err();
    assert!(matches!(err, Error::MissingVector { chunk: 1 }), "{err}");
    // Nothing of the failed file was kept.
    assert_eq!(live(&e).len(), 2);
    // Wrong-sized codes are refused.
    let mut p = e.idx.prepare(u.clone(), &t).unwrap();
    p.set_codes(1, VectorCodes::new(vec![0; 3], None)).unwrap();
    assert!(matches!(e.idx.writer().index_file(&p).unwrap_err(), Error::Invalid(_)));
    // Codes on any chunk with the same text serve every copy of it.
    let (u, t) = e.write_file("c.md", "fresh\n\nfresh", 0);
    let mut p = e.idx.prepare(u, &t).unwrap();
    e.idx.attach_vector(&mut p, 1, &vec_of("fresh")).unwrap();
    e.idx.writer().index_file(&p).unwrap();
    check_vectors(&e.idx, &live(&e));
    check_consistency(&e.db_path());
}

#[test]
fn rolled_back_transaction_leaves_no_trace() {
    let e = env(true);
    index_v(&e, "a.md", "a one\n\na two", 0);
    let (u1, t1) = e.write_file("b.md", "b one\n\nb two", 0);
    let mut p1 = e.idx.prepare(u1, &t1).unwrap();
    for i in e.idx.chunks_needing_vectors(&p1).unwrap() {
        let c = &p1.update().chunks[i];
        let v = vec_of(&t1[c.start..c.end]);
        e.idx.attach_vector(&mut p1, i, &v).unwrap();
    }
    let r: Result<()> = e.idx.writer().transaction(|tx| {
        tx.index_file(&p1)?;
        Err(Error::Invalid("give up".into()))
    });
    assert!(r.is_err());
    // b.md was never committed: the disk still has it, the index must not.
    std::fs::remove_file(e.root.join("b.md")).unwrap();
    let l = live(&e);
    assert_eq!(l.len(), 2);
    check_vectors(&e.idx, &l);
    assert_search_matches(&e.idx, &l, true, 2);
    index_v(&e, "c.md", "c one\n\nc two", 0);
    assert_eq!(slots(&e), vec![0, 1, 2, 3], "rolled-back slots are reused");
    check_vectors(&e.idx, &live(&e));
    check_consistency(&e.db_path());
}

#[test]
fn batch_does_not_reuse_a_slot_it_freed() {
    let e = env(false);
    let a = index_v(&e, "a.md", "x one\n\nx two", 0);
    let (u, t) = e.write_file("b.md", "y one\n\ny two", 0);
    let mut p = e.idx.prepare(u, &t).unwrap();
    for i in 0..2 {
        let c = &p.update().chunks[i];
        let v = vec_of(&t[c.start..c.end]);
        e.idx.attach_vector(&mut p, i, &v).unwrap();
    }
    e.idx
        .writer()
        .transaction(|tx| {
            tx.delete_file(a)?;
            tx.index_file(&p)
        })
        .unwrap();
    assert_eq!(slots(&e), vec![2, 3], "slots freed in a transaction wait for its commit");
    std::fs::remove_file(e.root.join("a.md")).unwrap();
    check_vectors(&e.idx, &live(&e));
    check_consistency(&e.db_path());
}

/// Many files sharing paragraphs at random levels, replaced, renamed and
/// deleted at random; after every step the index matches the model.
#[test]
fn search_equals_brute_force_under_random_edits() {
    let e = env(true);
    let pool: Vec<String> = (0..40).map(|i| format!("paragraph number {i} of the pool")).collect();
    let mut s = 12345u64;
    let mut rnd = |n: u64| {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (s >> 33) % n
    };
    let mut present: Vec<String> = Vec::new();
    for step in 0..60 {
        let op = rnd(10);
        if op < 6 || present.is_empty() {
            let name = format!("f{}.md", rnd(15));
            let paras: Vec<&str> = (0..1 + rnd(5)).map(|_| pool[rnd(pool.len() as u64) as usize].as_str()).collect();
            index_v(&e, &name, &paras.join("\n\n"), rnd(6) as i64);
            if !present.contains(&name) {
                present.push(name);
            }
        } else if op < 8 {
            let name = present.remove(rnd(present.len() as u64) as usize);
            let r = e.idx.reader().unwrap();
            let f = r.file_by_path(e.src, &name).unwrap().unwrap();
            drop(r);
            e.idx.writer().delete_file(f.file_id).unwrap();
            std::fs::remove_file(e.root.join(&name)).unwrap();
        } else {
            let i = rnd(present.len() as u64) as usize;
            let to = format!("r{step}.md");
            let r = e.idx.reader().unwrap();
            let f = r.file_by_path(e.src, &present[i]).unwrap().unwrap();
            drop(r);
            e.idx.writer().rename_file(f.file_id, e.src, &to).unwrap();
            std::fs::rename(e.root.join(&present[i]), e.root.join(&to)).unwrap();
            present[i] = to;
        }
        if step % 6 == 5 {
            let l = live(&e);
            check_vectors(&e.idx, &l);
            assert_search_matches(&e.idx, &l, true, 2);
        }
    }
    check_consistency(&e.db_path());
}

#[test]
fn reopen_keeps_everything() {
    let e = env(true);
    index_v(&e, "a.md", "one\n\ntwo", 2);
    index_v(&e, "b.md", "two\n\nthree", 1);
    let db = e.db_path();
    let l = live(&e);
    drop(e.idx);
    let idx = Index::open(&db, Arc::new(SimpleTokenizer), opts(true)).unwrap();
    check_vectors(&idx, &l);
    assert_search_matches(&idx, &l, true, 2);
}

#[test]
fn model_identity_is_checked_at_open() {
    let e = env(true);
    index_v(&e, "a.md", "content", 0);
    let db = e.db_path();
    drop(e.idx);
    let open = |o: Options| Index::open(&db, Arc::new(SimpleTokenizer), o).map(|_| ());
    let with = |f: &dyn Fn(&mut VectorConfig)| {
        let mut c = cfg(true);
        f(&mut c);
        Options { vectors: Some(c), key: test_key(), ..Options::default() }
    };
    let what = |r: Result<()>| match r {
        Err(Error::Incompatible { what, .. }) => what,
        other => panic!("expected Incompatible, got {other:?}"),
    };
    assert_eq!(what(open(with(&|c| c.model_id = "other".into()))), "model_id");
    assert_eq!(what(open(with(&|c| c.model_rev = "2".into()))), "model_rev");
    assert_eq!(what(open(with(&|c| c.dim = 128))), "dim");
    assert_eq!(what(open(with(&|c| c.int8 = None))), "quantisation");
    assert_eq!(what(open(with(&|c| c.int8 = Some(Int8Tier { dims: 16, seed: 7 })))), "quantisation");
    assert_eq!(what(open(Options { key: test_key(), ..Options::default() })), "model_id");
    // The right identity still opens.
    open(opts(true)).unwrap();

    // An index built without vectors is refused once it holds texts.
    let e2 = Env::new();
    e2.index("a.md", "content", 0);
    let db2 = e2.db_path();
    drop(e2.idx);
    let r = Index::open(&db2, Arc::new(SimpleTokenizer), opts(false)).map(|_| ());
    assert_eq!(what(r), "model_id");
}

#[test]
fn second_index_on_the_same_files_is_refused() {
    let e = env(false);
    let r = Index::open(e.db_path(), Arc::new(SimpleTokenizer), opts(false));
    assert!(matches!(r, Err(Error::VectorStore(_))), "{:?}", r.err());
}

#[test]
fn damaged_vector_files_are_an_error_not_a_wrong_answer() {
    let e = env(false);
    index_v(&e, "a.md", "one\n\ntwo\n\nthree", 0);
    let db = e.db_path();
    drop(e.idx);
    // A lost file.
    let b1 = format!("{}-vectors.b1", db.display());
    let saved = std::fs::read(&b1).unwrap();
    std::fs::remove_file(&b1).unwrap();
    let r = Index::open(&db, Arc::new(SimpleTokenizer), opts(false));
    assert!(matches!(r, Err(Error::VectorStore(_))), "{:?}", r.err());
    std::fs::write(&b1, &saved).unwrap();
    // Owners that do not match the database (as if the files came from
    // another index), found by the rebuild after an unclean close.
    let own = format!("{}-vectors.own", db.display());
    let mut o = std::fs::read(&own).unwrap();
    o[64] ^= 1;
    std::fs::write(&own, &o).unwrap();
    let lvl = format!("{}-vectors.lvl", db.display());
    let mut l = std::fs::read(&lvl).unwrap();
    l[24] = 0; // not clean
    std::fs::write(&lvl, &l).unwrap();
    let r = Index::open(&db, Arc::new(SimpleTokenizer), opts(false));
    assert!(matches!(r, Err(Error::VectorStore(_))), "{:?}", r.err());
}

#[test]
fn real_model_shape_384_with_128_tier() {
    let cfg = VectorConfig {
        model_id: "BAAI/bge-small-en-v1.5".into(),
        model_rev: "test".into(),
        dim: 384,
        int8: Some(Int8Tier { dims: 128, seed: 1 }),
        hot: None,
    };
    let e = Env::with_options(Options { vectors: Some(cfg), ..Options::default() });
    let text = "a\n\nb\n\nc";
    let (u, t) = e.write_file("a.md", text, 0);
    let mut p = e.idx.prepare(u, &t).unwrap();
    for i in 0..3 {
        e.idx.attach_vector(&mut p, i, &seeded_vec(i as u64, 384)).unwrap();
    }
    e.idx.writer().index_file(&p).unwrap();
    let r = e.idx.reader().unwrap();
    for i in 0..3u64 {
        let q = seeded_vec(i, 384);
        let hits = r.vector_search(&q, 0, 1, 0).unwrap();
        assert!(hits[0].score > 0.7, "{hits:?}");
        let hits = r.vector_search(&q, 0, 1, 3).unwrap();
        assert!(hits[0].score > 0.99, "{hits:?}");
        let loc = r.chunk_location(hits[0].chunk_id, 0).unwrap().unwrap();
        assert_eq!(loc.start, [0, 3, 6][i as usize]);
    }
    let sizes = r.size_report().unwrap();
    assert!(sizes.part("vectors.b1") >= 64 + 3 * 48);
    assert!(sizes.part("vectors.i8") >= 64 + 3 * 128);
}

#[test]
fn half_created_files_of_an_empty_index_are_recreated() {
    // As if the first open crashed while creating the files: one file is
    // missing, one is garbage. The index has no texts, so nothing is lost.
    let e = env(true);
    let db = e.db_path();
    let Env { idx, root, src, .. } = e;
    drop(idx);
    std::fs::remove_file(format!("{}-vectors.b1", db.display())).unwrap();
    std::fs::write(format!("{}-vectors.own", db.display()), b"garbage").unwrap();
    let idx = Index::open(&db, Arc::new(SimpleTokenizer), opts(true)).unwrap();
    let text = "one\n\ntwo";
    std::fs::write(root.join("a.md"), text).unwrap();
    let st = stat_path(&root.join("a.md")).unwrap();
    index_with_vectors(&idx, update_for(src, "a.md", text, st, 0, false), text).unwrap();
    let l = live_texts(&db, &|c: &ChunkRow| {
        std::fs::read_to_string(root.join(&c.rel_path)).unwrap()[c.start..c.end].to_string()
    });
    check_vectors(&idx, &l);
}
