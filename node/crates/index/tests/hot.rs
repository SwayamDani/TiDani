//! The 4-bit hot tier (RFC 0002 §3.9): format, promotion, search with 4-bit codes, eviction, demotion.

mod common;
use common::vec::*;
use common::*;
use index::*;

fn env(max_slots: usize, max_file_slots: usize) -> Env {
    let mut o = opts(false);
    o.vectors.as_mut().unwrap().hot = Some(HotTier { seed: 9, max_slots, max_file_slots });
    Env::with_options(o)
}

fn index_v(e: &Env, rel: &str, text: &str) -> FileId {
    let (u, t) = e.write_file(rel, text, 0);
    index_with_vectors(&e.idx, u, &t).unwrap()
}

/// Promotes `file` (whose full text is `text`) by re-embedding what it lacks, as the node's background job does.
fn promote(e: &Env, file: FileId, text: &str, now: i64) -> index::hot::Promotion {
    let miss = e.idx.reader().unwrap().hot_missing(file).unwrap();
    let c = common::open_db(e.db_path());
    let vecs: Vec<(i64, Vec<f32>)> = miss
        .iter()
        .map(|m| {
            let (s, en): (i64, i64) = c
                .query_row("SELECT start, end FROM chunks WHERE chunk_id = ?1", [m.chunk_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            (m.text_id, vec_of(&text[s as usize..en as usize]))
        })
        .collect();
    e.idx.writer().hot_promote(file, &vecs, now).unwrap()
}

fn has_code(e: &Env, text_id: i64) -> bool {
    e.idx.reader().unwrap().hot_code(text_id).unwrap().is_some()
}

fn text_ids(e: &Env, file: FileId) -> Vec<i64> {
    let c = common::open_db(e.db_path());
    let mut s = c.prepare("SELECT DISTINCT text_id FROM chunks WHERE file_id = ?1 ORDER BY text_id").unwrap();
    let v = s.query_map([file], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    v
}

const A: &str = "alpha one\n\nalpha two\n\nalpha three";
const B: &str = "beta one\n\nbeta two\n\nbeta three";

#[test]
fn format_version_is_bumped_and_the_tier_has_its_own_file() {
    assert_eq!(schema::FORMAT_VERSION, 4);
    let e = env(100, 100);
    index_v(&e, "a.md", A);
    let mut p = e.db_path().into_os_string();
    p.push("-vectors.i4");
    assert!(std::path::Path::new(&p).exists());
    // The tier is part of the quantisation (the file fingerprint), so a plain index and a hot-tier one differ.
    let mut c = cfg(false);
    let plain = c.quantisation();
    c.hot = Some(HotTier { seed: 9, max_slots: 1, max_file_slots: 1 });
    assert_ne!(plain, c.quantisation());
    assert!(c.quantisation().ends_with("+i4s9"));
}

#[test]
fn promotion_codes_the_missing_texts_of_a_queried_file() {
    let e = env(100, 100);
    let a = index_v(&e, "a.md", A);
    assert_eq!(e.idx.writer().hot_note_queried(&[a], 10).unwrap(), vec![a]);
    assert_eq!(e.idx.reader().unwrap().hot_missing(a).unwrap().len(), 3);
    let p = promote(&e, a, A, 10);
    assert_eq!(p.coded, 3);
    for t in text_ids(&e, a) {
        assert_eq!(e.idx.reader().unwrap().hot_code(t).unwrap().unwrap().len(), DIM / 2);
    }
    assert!(e.idx.reader().unwrap().hot_missing(a).unwrap().is_empty());
    assert!(e.idx.writer().hot_note_queried(&[a], 11).unwrap().is_empty(), "nothing left to promote");
    let files = e.idx.reader().unwrap().hot_files().unwrap();
    assert_eq!((files.len(), files[0].file_id, files[0].hit_at, files[0].slots), (1, a, 11, 3));
}

#[test]
fn few_promoted_candidates_leave_the_ranking_on_the_sign_bit_estimate() {
    // Fewer than 8 promoted candidates cannot calibrate the sign-bit scale to the cosine scale, so mixing the two
    // scales would push promoted texts above unpromoted ones; the list is ranked on the estimate alone.
    let e = env(100, 100);
    let a = index_v(&e, "a.md", A);
    let b = index_v(&e, "b.md", B);
    let q = vec_of("alpha two");
    let before = e.idx.reader().unwrap().vector_search(&q, 0, 3, 6).unwrap();
    promote(&e, a, A, 5);
    let after = e.idx.reader().unwrap().vector_search(&q, 0, 3, 6).unwrap();
    assert_eq!(after, before);
    // Unpromoted file b still ranks.
    assert!(after.iter().any(|h| text_ids(&e, b).contains(&h.text_id)));
}

#[test]
fn search_ranks_with_the_4bit_code_and_reports_scores_on_the_sign_bit_scale() {
    let e = env(100, 100);
    let big: String = (0..12).map(|i| format!("alpha paragraph number {i} with its own words {i}{i}\n\n")).collect();
    let a = index_v(&e, "a.md", &big);
    let b = index_v(&e, "b.md", B);
    let q = vec_of("alpha paragraph number 3 with its own words 33");
    let before = e.idx.reader().unwrap().vector_search(&q, 0, 5, 40).unwrap();
    promote(&e, a, &big, 5);
    let after = e.idx.reader().unwrap().vector_search(&q, 0, 5, 40).unwrap();
    assert_eq!(after[0].text_id, before[0].text_id);
    assert!(after.windows(2).all(|w| w[0].score >= w[1].score), "{after:?}");
    // The relevance floor is fitted on the sign-bit scale, so scores stay on it: an unpromoted text scores exactly
    // its sign-bit estimate, and the promoted exact match lands near the estimates, not near 1 on the cosine scale.
    let plain = e.idx.reader().unwrap().vector_search(&q, 0, 40, 0).unwrap();
    let estimate = |t: i64| plain.iter().find(|h| h.text_id == t).map(|h| h.score);
    for h in after.iter().filter(|h| text_ids(&e, b).contains(&h.text_id)) {
        assert_eq!(Some(h.score), estimate(h.text_id));
    }
    let top_estimate = plain.iter().map(|h| h.score).fold(f32::MIN, f32::max);
    assert!((after[0].score - top_estimate).abs() < 0.3, "{} vs estimate {}", after[0].score, top_estimate);
    // Without rescoring the tier is not used.
    let plain5 = e.idx.reader().unwrap().vector_search(&q, 0, 5, 0).unwrap();
    assert_eq!(plain5[0].score, before[0].score);
}

#[test]
fn promotion_is_bounded_and_evicts_the_least_recently_queried() {
    let e = env(4, 3);
    let a = index_v(&e, "a.md", A);
    let b = index_v(&e, "b.md", B);
    let big = "one\n\ntwo\n\nthree\n\nfour";
    let c = index_v(&e, "c.md", big);
    // A file over max_file_slots is never promoted.
    assert!(e.idx.writer().hot_note_queried(&[c], 1).unwrap().is_empty());
    assert_eq!(promote(&e, c, big, 1).coded, 0);
    promote(&e, a, A, 1);
    assert!(text_ids(&e, a).iter().all(|&t| has_code(&e, t)));
    // 3 + 3 > 4: promoting b demotes a, the older.
    let p = promote(&e, b, B, 2);
    assert_eq!(p.demoted, vec![a]);
    assert!(text_ids(&e, a).iter().all(|&t| !has_code(&e, t)));
    assert!(text_ids(&e, b).iter().all(|&t| has_code(&e, t)));
    // Demoted files can be promoted again when queried (and then evict b).
    assert_eq!(e.idx.writer().hot_note_queried(&[a], 3).unwrap(), vec![a]);
    assert_eq!(promote(&e, a, A, 3).demoted, vec![b]);
}

#[test]
fn idle_files_are_demoted() {
    let e = env(100, 100);
    let a = index_v(&e, "a.md", A);
    let b = index_v(&e, "b.md", B);
    promote(&e, a, A, 10);
    promote(&e, b, B, 10);
    e.idx.writer().hot_note_queried(&[b], 50).unwrap();
    assert_eq!(e.idx.writer().hot_demote_idle(40).unwrap(), vec![a]);
    assert!(text_ids(&e, a).iter().all(|&t| !has_code(&e, t)));
    assert!(text_ids(&e, b).iter().all(|&t| has_code(&e, t)));
    assert_eq!(e.idx.reader().unwrap().hot_files().unwrap().len(), 1);
}

#[test]
fn a_reused_slot_does_not_keep_the_old_code_and_deleted_files_are_forgotten() {
    let e = env(100, 100);
    let a = index_v(&e, "a.md", A);
    promote(&e, a, A, 1);
    assert!(e.idx.writer().delete_file(a).unwrap());
    let b = index_v(&e, "b.md", B); // takes the freed slots
    assert!(text_ids(&e, b).iter().all(|&t| !has_code(&e, t)));
    assert_eq!(e.idx.writer().hot_demote_idle(i64::MAX).unwrap(), Vec::<FileId>::new());
    assert!(e.idx.reader().unwrap().hot_files().unwrap().is_empty());
}

#[test]
fn an_index_without_the_tier_refuses_hot_calls() {
    let e = Env::with_options(opts(true));
    let a = index_v(&e, "a.md", A);
    assert!(e.idx.writer().hot_note_queried(&[a], 1).is_err());
    assert!(e.idx.reader().unwrap().hot_missing(a).is_err());
}

#[test]
fn deleting_a_file_drops_codes_shared_with_a_duplicate_so_slot_accounting_stays_exact() {
    let e = env(100, 100);
    let a = index_v(&e, "a.md", A);
    let b = index_v(&e, "b.md", A); // same texts, stored once
    assert_eq!(text_ids(&e, a), text_ids(&e, b));
    assert_eq!(promote(&e, a, A, 1).coded, 3);
    assert!(e.idx.writer().delete_file(a).unwrap());
    // No code survives without a listing that counts it.
    assert!(text_ids(&e, b).iter().all(|&t| !has_code(&e, t)));
    assert!(e.idx.reader().unwrap().hot_files().unwrap().is_empty());
    // The survivor re-promotes, and its listing counts exactly its codes.
    assert_eq!(promote(&e, b, A, 2).coded, 3);
    let files = e.idx.reader().unwrap().hot_files().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].slots, 3);
}
