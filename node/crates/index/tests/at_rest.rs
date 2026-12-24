//! At-rest encryption: with a key, no byte of the index directory shows the
//! content (before or after a WAL checkpoint), the index still answers, and a
//! missing, wrong or surplus key is a typed error.

mod common;
use common::vec::*;
use common::*;
use index::*;
use secrets::StoreKey;
use std::path::Path;
use std::sync::Arc;

const MARKER: &str = "ZEBRAQUARTZ-7319";

fn key(b: u8) -> StoreKey {
    StoreKey::from_bytes([b; 32])
}

/// The marker's byte forms: as is, lower and upper case, each in UTF-8,
/// UTF-16LE and UTF-16BE.
fn marker_forms() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for s in [MARKER.to_string(), MARKER.to_lowercase(), MARKER.to_uppercase()] {
        out.push(s.as_bytes().to_vec());
        out.push(s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect());
        out.push(s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect());
    }
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Every file of the index (`index.db`, its WAL and shm, the vector files),
/// not the source files beside them.
fn index_files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_file())
        .filter(|e| e.file_name().to_string_lossy().starts_with("index.db"))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()))
        .collect()
}

/// Files of the index directory that show the marker.
fn leaks(dir: &Path) -> Vec<String> {
    let forms = marker_forms();
    index_files(dir).into_iter().filter(|(_, b)| forms.iter().any(|f| contains(b, f))).map(|(n, _)| n).collect()
}

fn open(dir: &Path, key: Option<StoreKey>) -> Result<Index> {
    Index::open(dir.join("index.db"), Arc::new(SimpleTokenizer), Options { key, ..opts(true) })
}

const BODY: &str = "ZEBRAQUARTZ-7319 is the codeword of the quarterly plan";

/// Indexes the marker file (a path with the marker too, stored text) and two
/// others, with vectors.
fn fill(idx: &Index, dir: &Path) {
    let src = idx.writer().source(dir.join("files").to_str().unwrap()).unwrap();
    for (rel, text) in [
        (format!("{MARKER}-notes.md"), BODY.to_string()),
        ("other.md".to_string(), "an unrelated paragraph about gardens".to_string()),
        ("more.md".to_string(), "another one about harbours and ships".to_string()),
    ] {
        let u = update_for(src, &rel, &text, FileStat { size: text.len() as u64, mtime_ns: 1 }, 0, true);
        index_with_vectors(idx, u, &text).unwrap();
    }
}

fn first_text_id(dir: &Path) -> i64 {
    let c = open_db_keyed(dir);
    c.query_row("SELECT min(text_id) FROM texts", [], |r| r.get(0)).unwrap()
}

/// A raw connection with this file's key (tests here pick keys themselves).
fn open_db_keyed(dir: &Path) -> rusqlite::Connection {
    let c = rusqlite::Connection::open(dir.join("index.db")).unwrap();
    c.execute_batch(&key(42).derive(secrets::purpose::INDEX_DB).sqlcipher_pragma()).unwrap();
    c
}

#[test]
fn sqlcipher_is_linked() {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    let v: String = c.query_row("PRAGMA cipher_version", [], |r| r.get(0)).unwrap();
    assert!(!v.is_empty(), "this build is plain SQLite, not SQLCipher");
}

#[test]
fn nothing_readable_on_disk_before_or_after_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open(dir.path(), Some(key(42))).unwrap();
    fill(&idx, dir.path());

    // The WAL holds the data and has not been checkpointed.
    let wal = std::fs::metadata(dir.path().join("index.db-wal")).unwrap().len();
    assert!(wal > 0, "expected an uncheckpointed WAL");
    assert_eq!(leaks(dir.path()), Vec::<String>::new(), "before checkpoint");

    // Search works with the key (a pooled reader opens its own keyed connection).
    {
        let r = idx.reader().unwrap();
        assert!(!r.keyword_search("zebraquartz", 0, 10).unwrap().is_empty());
        let hits = r.vector_search(&vec_of(BODY), 0, 3, 0).unwrap();
        assert_eq!(hits[0].text_id, 1);
        let hits = r.vector_search(&vec_of(BODY), 0, 3, 5).unwrap();
        assert_eq!(hits[0].text_id, 1, "rescored through the int8 tier");
    }

    idx.writer().checkpoint().unwrap();
    idx.writer().settle().unwrap();
    assert_eq!(leaks(dir.path()), Vec::<String>::new(), "after checkpoint");
    drop(idx);
    assert_eq!(leaks(dir.path()), Vec::<String>::new(), "after close");

    // And it reopens and still answers.
    let idx = open(dir.path(), Some(key(42))).unwrap();
    let r = idx.reader().unwrap();
    assert!(!r.keyword_search("zebraquartz", 0, 10).unwrap().is_empty());
    assert_eq!(r.vector_search(&vec_of(BODY), 0, 1, 0).unwrap()[0].text_id, 1);
}

#[test]
fn the_check_finds_the_marker_in_a_plaintext_index() {
    // Without this the "nothing readable" test could pass by looking wrong.
    let dir = tempfile::tempdir().unwrap();
    let idx = open(dir.path(), None).unwrap();
    fill(&idx, dir.path());
    idx.writer().checkpoint().unwrap();
    let l = leaks(dir.path());
    assert!(l.contains(&"index.db".to_string()), "{l:?}");
    // Plaintext vector files hold the codes verbatim.
    let code = idx.encode_vector(&vec_of(BODY)).unwrap();
    let b1 = std::fs::read(dir.path().join("index.db-vectors.b1")).unwrap();
    assert!(contains(&b1, code.bits()));
}

#[test]
fn vector_records_round_trip_and_are_ciphertext_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open(dir.path(), Some(key(42))).unwrap();
    fill(&idx, dir.path());
    let want = idx.encode_vector(&vec_of(BODY)).unwrap();
    let tid = first_text_id(dir.path());
    let got = idx.reader().unwrap().vector_record(tid).unwrap().unwrap().0;
    assert_eq!(got, want);

    idx.writer().checkpoint().unwrap();
    let b1 = std::fs::read(dir.path().join("index.db-vectors.b1")).unwrap();
    let i8f = std::fs::read(dir.path().join("index.db-vectors.i8")).unwrap();
    assert!(!contains(&b1, want.bits()), "sign code stored in the clear");
    assert!(!contains(&i8f, want.int8().unwrap()), "int8 code stored in the clear");
    assert_eq!(b1[40], 2, "encrypted flag (format with id reservation)");
}

#[test]
fn another_key_none_or_a_key_on_plaintext_is_a_typed_error() {
    fn is_enc(e: Result<Index>) -> bool {
        matches!(e, Err(Error::Incompatible { what: "encryption", .. }))
    }
    let dir = tempfile::tempdir().unwrap();
    let idx = open(dir.path(), Some(key(42))).unwrap();
    fill(&idx, dir.path());
    drop(idx);
    assert!(is_enc(open(dir.path(), Some(key(43)))), "wrong key");
    assert!(is_enc(open(dir.path(), None)), "no key");
    // The right key still works afterwards.
    assert!(open(dir.path(), Some(key(42))).is_ok());

    let plain = tempfile::tempdir().unwrap();
    let idx = open(plain.path(), None).unwrap();
    fill(&idx, plain.path());
    drop(idx);
    assert!(is_enc(open(plain.path(), Some(key(42)))), "plaintext index, key given");
    assert!(open(plain.path(), None).is_ok());
}

#[test]
fn the_error_never_shows_the_key() {
    let dir = tempfile::tempdir().unwrap();
    drop(open(dir.path(), Some(key(42))).unwrap());
    let Err(e) = open(dir.path(), Some(key(43))) else { panic!("opened with the wrong key") };
    let shown = format!("{e} {e:?}");
    let k = key(43);
    let hex = k.derive(secrets::purpose::INDEX_DB).hex();
    assert!(!shown.contains(hex.as_str()) && !shown.contains(k.encode().as_str()));
}

#[test]
fn two_indexes_with_one_key_differ_on_disk() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (ia, ib) = (open(a.path(), Some(key(42))).unwrap(), open(b.path(), Some(key(42))).unwrap());
    fill(&ia, a.path());
    fill(&ib, b.path());
    ia.writer().checkpoint().unwrap();
    ib.writer().checkpoint().unwrap();
    for f in ["index.db-vectors.b1", "index.db-vectors.i8"] {
        let (fa, fb) = (std::fs::read(a.path().join(f)).unwrap(), std::fs::read(b.path().join(f)).unwrap());
        assert_ne!(fa[24..40], fb[24..40], "{f}: salts must differ");
        assert_ne!(fa[64..], fb[64..], "{f}: same codes, different ciphertext");
    }
    // The same codes decrypt equal in both.
    let tid = 1;
    let ra = ia.reader().unwrap().vector_record(tid).unwrap().unwrap().0;
    let rb = ib.reader().unwrap().vector_record(tid).unwrap().unwrap().0;
    assert_eq!(ra, rb);
}

#[test]
fn a_reset_file_set_gets_a_new_salt() {
    let dir = tempfile::tempdir().unwrap();
    drop(open(dir.path(), Some(key(42))).unwrap());
    let salt = |d: &Path| std::fs::read(d.join("index.db-vectors.b1")).unwrap()[24..40].to_vec();
    let first = salt(dir.path());
    assert_ne!(first, vec![0u8; 16]);
    // An index with no texts resets its vector files at open.
    drop(open(dir.path(), Some(key(42))).unwrap());
    assert_ne!(first, salt(dir.path()));
}

#[test]
fn the_scan_skips_ineligible_slots_and_matches_the_plaintext_ranking() {
    // Same data keyed and unkeyed: the same hits in the same order at every level.
    let (k, p) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (ik, ip) = (open(k.path(), Some(key(42))).unwrap(), open(p.path(), None).unwrap());
    for (idx, dir) in [(&ik, k.path()), (&ip, p.path())] {
        let src = idx.writer().source(dir.join("files").to_str().unwrap()).unwrap();
        for i in 0..40 {
            let text = format!("paragraph number {i} about topic {}", i * 7 % 11);
            let u = update_for(
                src,
                &format!("f{i}.md"),
                &text,
                FileStat { size: text.len() as u64, mtime_ns: 1 },
                (i % 3) as i64,
                false,
            );
            index_with_vectors(idx, u, &text).unwrap();
        }
    }
    for level in 0..3 {
        for q in 0..5 {
            let v = seeded_vec(q, DIM);
            let a = ik.reader().unwrap().vector_search(&v, level, 10, 0).unwrap();
            let b = ip.reader().unwrap().vector_search(&v, level, 10, 0).unwrap();
            assert_eq!(a, b, "level {level} query {q}");
            let a = ik.reader().unwrap().vector_search(&v, level, 10, 20).unwrap();
            let b = ip.reader().unwrap().vector_search(&v, level, 10, 20).unwrap();
            assert_eq!(a, b, "rescored, level {level} query {q}");
        }
    }
}

#[test]
fn a_rolled_back_transaction_burns_its_text_ids() {
    use index::vectors::counter_log;
    let dir = tempfile::tempdir().unwrap();
    let idx = open(dir.path(), Some(key(42))).unwrap();
    let src = idx.writer().source(dir.path().join("files").to_str().unwrap()).unwrap();
    let mk =
        |rel: &str, text: &str| update_for(src, rel, text, FileStat { size: text.len() as u64, mtime_ns: 1 }, 0, false);
    counter_log::start();
    // Two new texts; only the first gets a vector, so the transaction writes
    // one record and then fails with MissingVector: it rolls back.
    let text = "first paragraph of the doomed file\n\nsecond paragraph of the doomed file";
    let mut p = idx.prepare(mk("doomed.md", text), text).unwrap();
    let need = idx.chunks_needing_vectors(&p).unwrap();
    assert_eq!(need.len(), 2);
    let c = p.update().chunks[need[0]].clone();
    idx.attach_vector(&mut p, need[0], &vec_of(&text[c.start..c.end])).unwrap();
    assert!(matches!(idx.writer().index_file(&p), Err(Error::MissingVector { .. })));
    // The next texts, in transactions that commit, must not reuse the id.
    let t2 = "a paragraph that commits";
    index_with_vectors(&idx, mk("ok.md", t2), t2).unwrap();
    let t3 = "another paragraph that commits";
    index_with_vectors(&idx, mk("ok2.md", t3), t3).unwrap();
    let ids = counter_log::take();
    assert_eq!(ids.len(), 3, "{ids:?}");
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 3, "an id encrypted two records: {ids:?}");
    // The committed ids are the ones SQLite holds, past the burned one.
    let committed: Vec<i64> = {
        let c = open_db_keyed(dir.path());
        let mut s = c.prepare("SELECT text_id FROM texts ORDER BY text_id").unwrap();
        let v = s.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
        v
    };
    assert_eq!(committed, ids[1..].to_vec());
    assert!(committed[0] > ids[0]);
    let r = idx.reader().unwrap();
    assert_eq!(r.vector_search(&vec_of(t2), 0, 1, 0).unwrap()[0].text_id, committed[0]);
}

#[test]
fn ids_after_a_reopen_start_past_the_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let idx = open(dir.path(), Some(key(42))).unwrap();
    fill(&idx, dir.path());
    drop(idx);
    let idx = open(dir.path(), Some(key(42))).unwrap();
    let src = idx.writer().source(dir.path().join("files").to_str().unwrap()).unwrap();
    let t = "a paragraph after the reopen";
    let u = update_for(src, "after.md", t, FileStat { size: t.len() as u64, mtime_ns: 1 }, 0, false);
    index_with_vectors(&idx, u, t).unwrap();
    let max: i64 = open_db_keyed(dir.path()).query_row("SELECT max(text_id) FROM texts", [], |r| r.get(0)).unwrap();
    assert!(max >= 4096, "ids after a reopen must skip the reserved block: {max}");
}
