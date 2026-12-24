//! At-rest acceptance: after indexing a corpus of planted markers and answering retrievals in
//! every mode, a byte-level scan of the node's home directory (and of the scratch directory
//! its helpers write temporary files to) finds no marker outside the original files.
//!
//! The scan looks for each marker as UTF-8 (as is, lower, upper case), UTF-16LE/BE, base64 at
//! the three alignments (standard and URL-safe, the stable middle of the encoding), and hex,
//! in every file as it is and in every zstd frame, gzip and zlib stream found inside it.
//!
//! A CONTROL run of the same scenario with `key: None` must find the content markers: a keyed
//! run that passes means something only if the same scan can see them in plaintext.
//!
//! Kinds the control proves (asserted in the test, per kind): html and rtf (through the
//! convert worker), txt, md and code in encodings that are not UTF-8 (their converted text is
//! stored), csv_small header and cell (the re-read path), csv_big cell and header (the
//! copied-into-DuckDB path; also checked in `tabular.duckdb` itself), and the name markers
//! somewhere in the home. Plain UTF-8 txt, md and code (`txt`, `md`, `code`) are NOT proven
//! by the control: the index keeps no copy of them (`store_text: false`, the passage is read
//! back from the file by span), so an unkeyed home holds nothing to find either. The keyed
//! scan still looks for them, and the retrievals prove they were read.
//!
//! One `#[test]`: it sets process-wide state (TMPDIR, SQLITE_TMPDIR, fd 2) before anything
//! spawns, so it must be the only test of this binary.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs, unsafe_code)]

mod common;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aligner::access::FileAccessLog;
use aligner::handler::Handler;
use aligner::ingestor::Ingestor;
use aligner::node::{Config, Node};
use aligner::paths::Home;
use base64::Engine;
use common::*;
use relay::frames::{Mode, Vertical};
use relay::retrieval::{AccessLog, AccessOutcome, AccessRecord};
use secrets::StoreKey;
use serde_json::json;

// Content markers: mixed case (so the lower and upper forms differ from the original) and
// alphanumeric (so the tokenizer keeps them whole and no sanitiser rewrites them).
const C_TXT: &str = "QzxTxtMark41aB";
const C_MD: &str = "QzxMdMark52cD";
const C_CODE: &str = "QzxCodeMark63eF";
const C_HTML: &str = "QzxHtmlMark74gH";
const C_RTF: &str = "QzxRtfMark85iJ";
// The same three plain kinds again, in encodings the index cannot read back from the file by
// span (not valid UTF-8), so it stores their converted text.
const C_TXT_L1: &str = "QzxTxtLatin1Mark3uV";
const C_MD_U16: &str = "QzxMdUtf16Mark4wX";
const C_CODE_L1: &str = "QzxCodeLatin1Mark5yZ";
const C_CSV_CELL: &str = "QzxCsvCell96kL";
const C_CSV_HDR: &str = "QzxCsvHdr07mN";
const C_BIG_CELL: &str = "QzxBigCell18oP";
const C_BIG_HDR: &str = "QzxBigHdr29qR";
// Name markers: in a folder name and file names only.
const N_DIR: &str = "NmkDirZ31sT";
const N_TXT: &str = "NmkTxtZ42uV";
const N_CSV: &str = "NmkCsvZ53wX";

const CONTENT: [(&str, &str); 12] = [
    ("txt", C_TXT),
    ("md", C_MD),
    ("code", C_CODE),
    ("html", C_HTML),
    ("rtf", C_RTF),
    ("txt latin1", C_TXT_L1),
    ("md utf16", C_MD_U16),
    ("code latin1", C_CODE_L1),
    ("csv_small cell", C_CSV_CELL),
    ("csv_small header", C_CSV_HDR),
    ("csv_big cell", C_BIG_CELL),
    ("csv_big header", C_BIG_HDR),
];
const NAMES: [(&str, &str); 3] = [("folder name", N_DIR), ("txt file name", N_TXT), ("csv file name", N_CSV)];

/// Over the re-read ceiling (20,000 data rows, tabular::store::RereadOptions), so the file is
/// copied into DuckDB.
const BIG_ROWS: usize = 20_500;

fn key() -> StoreKey {
    StoreKey::from_bytes([42; 32])
}

fn write(path: &Path, body: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// Every file shares "harbour ledger" (what the questions say) and none of the questions
/// says a marker.
fn corpus(root: &Path) {
    write(&root.join(format!("{N_DIR}/{N_TXT}_notes.txt")), format!("The harbour ledger records the codeword {C_TXT} for the quarterly plan.\nA second line about the harbour ledger.\n"));
    write(
        &root.join(format!("{N_DIR}/deep/readme.md")),
        format!("# Harbour ledger\n\nThe markdown page of the harbour ledger names {C_MD} twice. {C_MD}.\n"),
    );
    write(
        &root.join("src/tally.py"),
        format!("# harbour ledger tally\nTOTAL = 3  # {C_CODE}\n\ndef harbour_ledger():\n    return '{C_CODE}'\n"),
    );
    write(&root.join("web/page.html"), format!("<html><body><nav>menu</nav><main><h1>Harbour ledger</h1><p>The harbour ledger ferry leaves at {C_HTML}.</p></main></body></html>"));
    write(
        &root.join("docs/memo.rtf"),
        format!("{{\\rtf1\\ansi\\deff0 {{\\fonttbl{{\\f0 Times New Roman;}}}}\\f0\\fs24 The harbour ledger {C_RTF} harbour ledger memo.\\par A second paragraph about the harbour ledger.\\par}}"),
    );
    let latin1 = |s: &str| s.chars().map(|c| if c == '~' { 0xE9 } else { c as u8 }).collect::<Vec<u8>>();
    write(
        &root.join("legacy/latin.txt"),
        latin1(&format!("The harbour ledger of the caf~ {C_TXT_L1} harbour ledger.\n")),
    );
    write(
        &root.join("legacy/old.py"),
        latin1(&format!("# harbour ledger caf~\nharbour_ledger_name = '{C_CODE_L1}'  # the harbour ledger name\n")),
    );
    let mut wide = vec![0xFF, 0xFE];
    wide.extend(
        format!("# Harbour ledger\n\nThe harbour ledger {C_MD_U16} harbour ledger.\n")
            .encode_utf16()
            .flat_map(u16::to_le_bytes),
    );
    write(&root.join("legacy/wide.md"), wide);
    let mut small = format!("id,harbour ledger note,{C_CSV_HDR}\n");
    for i in 0..30 {
        small.push_str(&format!("{i},harbour ledger {C_CSV_CELL} row {i},{}\n", i * 3));
    }
    write(&root.join(format!("sheets/{N_CSV}_small.csv")), small);
    // The marker cell is the same in every row (stored once in a dictionary); the other
    // columns vary.
    let mut big = format!("id,harbour_ledger,{C_BIG_HDR},amount\n");
    for i in 0..BIG_ROWS {
        big.push_str(&format!("{i},harbour,{C_BIG_CELL},{}\n", i * 7 % 1000));
    }
    write(&root.join("sheets/ledger_big.csv"), big);
}

// ---------------------------------------------------------------- the node

fn open(home: &Path, key: Option<StoreKey>, scratch: &Path) -> Arc<Node> {
    let t = scratch.display().to_string();
    let worker = convert::isolate::WorkerCommand {
        program: PathBuf::from(env!("CARGO_BIN_EXE_aligner")),
        args: vec!["convert-worker".into()],
        env: vec![("TMPDIR".into(), t.clone()), ("SQLITE_TMPDIR".into(), t)],
    };
    Arc::new(
        Node::open(Config {
            home: Home::at(home),
            model_dir: tiny_model(),
            worker: Some(worker),
            query_threads: 1,
            tabular: true,
            sources_file: None,
            key,
        })
        .unwrap(),
    )
}

/// Redirects fd 2 into a file for the guard's life: the node's local log lines go to stderr
/// (nodelog), and so do the convert worker child's.
struct Stderr {
    saved: i32,
    path: PathBuf,
}

impl Stderr {
    fn capture(path: PathBuf) -> Stderr {
        use std::os::fd::IntoRawFd;
        let f = std::fs::File::create(&path).unwrap().into_raw_fd();
        let saved = unsafe { libc::dup(2) };
        assert!(saved >= 0 && unsafe { libc::dup2(f, 2) } >= 0);
        unsafe { libc::close(f) };
        Stderr { saved, path }
    }
    fn finish(self) -> Vec<u8> {
        std::fs::read(&self.path).unwrap()
    }
}

impl Drop for Stderr {
    fn drop(&mut self) {
        unsafe {
            libc::dup2(self.saved, 2);
            libc::close(self.saved);
        }
        // A panic message went into the file: show the end of it.
        if std::thread::panicking() {
            let s = std::fs::read_to_string(&self.path).unwrap_or_default();
            let from = s.len().saturating_sub(4000);
            let from = (from..s.len()).find(|i| s.is_char_boundary(*i)).unwrap_or(s.len());
            eprintln!("--- captured stderr (end) ---\n{}", &s[from..]);
        }
    }
}

/// Index, ask in every mode, log the accesses, settle and close, as `aligner serve` does at
/// shutdown. `inspect` runs once the node is settled but still open. Returns every result text
/// the retrievals returned (what proves the reads happened).
fn scenario(home: &Path, data: &Path, key: Option<StoreKey>, scratch: &Path, inspect: &mut dyn FnMut()) -> String {
    let node = open(home, key.clone(), scratch);
    node.registry.add(data).unwrap();
    let ing: Arc<Ingestor> = index_all(&node);
    let handler = Handler::new(node.clone(), None);
    let access = key.as_ref().map(|k| FileAccessLog::open(&node.home.access_log(), k).unwrap());

    let mut returned = String::new();
    let mut ask_log = |v: serde_json::Value, mode: Mode, verticals: Vec<Vertical>| {
        let req = request(v);
        let out = ask(&handler, "ZZ", &req).unwrap_or_else(|e| panic!("{req:?}: {e:?}"));
        for r in &out.results {
            returned.push_str(&r.text);
            returned.push('\n');
            returned.push_str(&r.source);
            returned.push('\n');
        }
        for n in &out.source_names {
            returned.push_str(n);
            returned.push('\n');
        }
        if let Some(a) = &access {
            a.record(&AccessRecord {
                at_unix: 1.0,
                request_id: "r".into(),
                grant_id: Some("g".into()),
                level: relay::clearance::Clearance::parse("ZZ").ok(),
                mode: Some(mode),
                verticals,
                result_count: out.results.len(),
                source_count: out.source_names.len(),
                outcome: AccessOutcome::Served,
            });
        }
        out
    };
    let all = vec![Vertical::Text, Vertical::Code, Vertical::Tabular];
    // Questions say none of the markers.
    for q in [
        "what does the harbour ledger say",
        "harbour ledger codeword",
        "harbour ledger tally total",
        "ferry leaves harbour ledger",
    ] {
        ask_log(
            json!({"mode": "search", "query": q, "top_k": 30, "query_type": "keyword", "verticals": ["text", "code", "tabular"]}),
            Mode::Search,
            all.clone(),
        );
    }
    ask_log(
        json!({"mode": "search", "query": "harbour ledger", "top_k": 30, "query_type": "search", "verticals": ["text", "code"]}),
        Mode::Search,
        vec![Vertical::Text, Vertical::Code],
    );
    ask_log(
        json!({"mode": "search", "query": "harbour ledger name", "top_k": 30, "query_type": "keyword", "verticals": ["code"]}),
        Mode::Search,
        vec![Vertical::Code],
    );
    ask_log(
        json!({"mode": "sources", "query": "harbour ledger", "top_k": 30, "query_type": "keyword"}),
        Mode::Sources,
        vec![],
    );
    let schema = ask_log(
        json!({"mode": "schema", "query": "harbour ledger", "top_k": 10, "schema_opts": {"full": true}}),
        Mode::Schema,
        vec![],
    );
    // Files nobody classified are at the top of the ladder: the grant is ZZ.
    let tables: Vec<String> = schema.results[0].metadata["tables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_string())
        .collect();
    assert!(tables.len() >= 2, "schema names fewer than two tables: {tables:?}");
    for t in &tables {
        ask_log(
            json!({"mode": "sql", "query": "x", "top_k": 5, "sql": format!("SELECT * FROM {t} LIMIT 5")}),
            Mode::Sql,
            vec![],
        );
    }

    // The access log's records are on disk; settle the stores and look while still open.
    Ingestor::settle_stores(&node).unwrap();
    inspect();
    drop(access);
    drop(handler);
    let _ = ing.gov.shutdown();
    drop(ing);
    drop(node);
    returned
}

// ---------------------------------------------------------------- the scan

struct Needle {
    label: String,
    bytes: Vec<u8>,
}

fn forms(kind: &str, m: &str) -> Vec<Needle> {
    let mut out = Vec::new();
    let mut add = |form: &str, bytes: Vec<u8>| out.push(Needle { label: format!("{kind} {m} as {form}"), bytes });
    let variants = [("as is", m.to_string()), ("lower", m.to_lowercase()), ("upper", m.to_uppercase())];
    for (v, s) in &variants {
        add(&format!("utf8 {v}"), s.as_bytes().to_vec());
        add(&format!("utf16le {v}"), s.encode_utf16().flat_map(u16::to_le_bytes).collect());
        add(&format!("utf16be {v}"), s.encode_utf16().flat_map(u16::to_be_bytes).collect());
        add(&format!("hex lower {v}"), hex(s.as_bytes(), false).into_bytes());
        add(&format!("hex upper {v}"), hex(s.as_bytes(), true).into_bytes());
    }
    // base64: the characters of the encoding that depend only on the marker's own bytes, at
    // each of the three alignments it can have in a stream.
    for (v, s) in &variants[..2] {
        for off in 0..3usize {
            let mut padded = vec![0u8; off];
            padded.extend_from_slice(s.as_bytes());
            let std = base64::engine::general_purpose::STANDARD_NO_PAD.encode(&padded);
            let first = (off * 8).div_ceil(6);
            let end = padded.len() * 8 / 6;
            let mid = &std[first..end];
            assert!(mid.len() >= 8, "stable middle too short to be a meaningful needle");
            add(&format!("base64 align {off} {v}"), mid.as_bytes().to_vec());
            add(&format!("base64url align {off} {v}"), mid.replace('+', "-").replace('/', "_").into_bytes());
        }
    }
    out
}

fn hex(b: &[u8], upper: bool) -> String {
    b.iter().map(|x| if upper { format!("{x:02X}") } else { format!("{x:02x}") }).collect()
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    find_at(hay, needle).is_some()
}

fn find_at(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn all_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            all_files(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// Embedded streams found in `bytes` (zstd frames, gzip and zlib streams), decompressed, at
/// most 64 MiB each. A candidate that does not decode is ignored: it is noise.
fn embedded(bytes: &[u8]) -> Vec<Vec<u8>> {
    const CAP: u64 = 64 << 20;
    let mut out = Vec::new();
    for i in 0..bytes.len().saturating_sub(4) {
        let w = &bytes[i..];
        let mut buf = Vec::new();
        if w.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
            if let Ok(d) = zstd::stream::read::Decoder::new(w) {
                let _ = d.take(CAP).read_to_end(&mut buf);
            }
        } else if w.starts_with(&[0x1F, 0x8B, 0x08]) {
            let _ = flate2::read::GzDecoder::new(w).take(CAP).read_to_end(&mut buf);
        } else if w[0] == 0x78 && matches!(w[1], 0x01 | 0x5E | 0x9C | 0xDA) {
            let _ = flate2::read::ZlibDecoder::new(w).take(CAP).read_to_end(&mut buf);
        }
        if buf.len() >= 8 {
            out.push(buf);
        }
    }
    out
}

struct Hit {
    file: PathBuf,
    offset: usize,
    label: String,
    inside: &'static str,
}

fn scan(dirs: &[&Path], needles: &[Needle]) -> Vec<Hit> {
    let mut files = Vec::new();
    for d in dirs {
        all_files(d, &mut files);
    }
    let mut hits = Vec::new();
    for f in files {
        let Ok(bytes) = std::fs::read(&f) else { continue };
        let mut views: Vec<(&'static str, Vec<u8>)> = Vec::new();
        for d in embedded(&bytes) {
            views.push(("decompressed stream", d));
        }
        views.push(("raw", bytes));
        for (inside, v) in &views {
            for n in needles {
                if let Some(offset) = find_at(v, &n.bytes) {
                    hits.push(Hit { file: f.clone(), offset, label: n.label.clone(), inside });
                }
            }
        }
    }
    hits
}

fn describe(hits: &[Hit]) -> String {
    hits.iter()
        .map(|h| format!("  {} offset {} ({}): {}", h.file.display(), h.offset, h.inside, h.label))
        .collect::<Vec<_>>()
        .join("\n")
}

fn entropy(b: &[u8]) -> f64 {
    let mut c = [0u64; 256];
    for x in b {
        c[*x as usize] += 1;
    }
    let n = b.len() as f64;
    c.iter().filter(|&&k| k > 0).map(|&k| -(k as f64 / n) * (k as f64 / n).log2()).sum()
}

fn needles(items: &[(&str, &str)]) -> Vec<Needle> {
    items.iter().flat_map(|(k, m)| forms(k, m)).collect()
}

fn find_one(dir: &Path, pred: impl Fn(&str) -> bool) -> Option<PathBuf> {
    let mut files = Vec::new();
    all_files(dir, &mut files);
    files.into_iter().find(|p| pred(&p.file_name().unwrap().to_string_lossy()))
}

#[cfg(unix)]
fn assert_private_modes(home: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fn walk(dir: &Path) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let t = e.file_type().unwrap();
            let mode = std::fs::symlink_metadata(&p).unwrap().permissions().mode() & 0o777;
            if t.is_dir() {
                assert_eq!(mode, 0o700, "directory {} is {mode:o}", p.display());
                walk(&p);
            } else if t.is_file() {
                assert_eq!(mode, 0o600, "file {} is {mode:o}", p.display());
            }
        }
    }
    let m = std::fs::metadata(home).unwrap().permissions().mode() & 0o777;
    assert_eq!(m, 0o700, "home is {m:o}");
    walk(home);
}

// ---------------------------------------------------------------- the test

#[test]
fn nothing_of_the_corpus_is_readable_in_the_home() {
    let root = tempfile::tempdir().unwrap();
    let scratch = root.path().join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    // Temporary files of this process and of every child it spawns (the convert worker, which
    // is also given it explicitly; DuckDB and SQLite spill files) land where the scan looks.
    std::env::set_var("TMPDIR", &scratch);
    std::env::set_var("SQLITE_TMPDIR", &scratch);

    let data = root.path().join("data");
    corpus(&data);
    let content = needles(&CONTENT);
    let names = needles(&NAMES);

    // ---- the keyed run
    let home = root.path().join("home");
    let err = Stderr::capture(root.path().join("stderr_keyed.log"));
    let mut mid_hits = Vec::new();
    let returned = scenario(&home, &data, Some(key()), &scratch, &mut || {
        mid_hits = scan(&[&home, &scratch], &content);
    });
    let stderr = err.finish();

    // The retrievals did read the content (so the scan below has something to find). Column
    // names may be folded to lower case by a store, hence the case-insensitive comparison.
    for (kind, m) in CONTENT {
        assert!(
            returned.to_lowercase().contains(&m.to_lowercase()),
            "no retrieval returned the {kind} marker {m}: the read did not happen"
        );
    }
    for (kind, m) in NAMES {
        assert!(returned.contains(m), "no retrieval returned the {kind} marker {m}");
    }

    assert!(mid_hits.is_empty(), "content readable while the node is open and settled:\n{}", describe(&mid_hits));
    let hits = scan(&[&home, &scratch], &content);
    assert!(hits.is_empty(), "content readable in the home after closing:\n{}", describe(&hits));
    let name_hits = scan(&[&home, &scratch], &names);
    assert!(name_hits.is_empty(), "a file or folder name is readable in the home:\n{}", describe(&name_hits));

    // sources.json may hold the source root's path and nothing else of the corpus.
    let sources = std::fs::read_to_string(home.join("sources.json")).unwrap();
    assert!(sources.contains(data.file_name().unwrap().to_str().unwrap()), "{sources}");

    // The files the scan is about exist (so it did look at them).
    let index_db = home.join("index/index.db");
    let duck = home.join("index/tabular.duckdb");
    assert!(
        index_db.is_file() && duck.is_file(),
        "index.db or tabular.duckdb missing: the big sheet was not copied into DuckDB"
    );
    let vectors = find_one(&home.join("index"), |n| n.ends_with(".b1")).expect("no .b1 vector file");
    assert!(home.join("access.log").is_file());

    // No store starts with the plaintext SQLite header (index.db, the tabular registry, any
    // other database file).
    let mut all = Vec::new();
    all_files(&home, &mut all);
    for f in &all {
        let b = std::fs::read(f).unwrap();
        assert!(!b.starts_with(b"SQLite format 3\0"), "{} is a plaintext SQLite file", f.display());
    }
    println!(
        "files in the keyed home: {:?}",
        all.iter().map(|p| p.strip_prefix(&home).unwrap().display().to_string()).collect::<Vec<_>>()
    );

    // Entropy. Ciphertext of a few tens of kilobytes or more measures about 7.99 bits per
    // byte (the bound for n random bytes is log2(256) minus a sampling bias of about
    // 255/(2 n ln 2)). Plain text is near 4.5 and any plaintext store (headers, zero padding,
    // small integers, repeated structure) falls well below 7. 7.5 leaves room for a header or
    // a block of padding in an encrypted file and sits far above every plaintext store.
    let idx = std::fs::read(&index_db).unwrap();
    let vec_bytes = std::fs::read(&vectors).unwrap();
    let duck_bytes = std::fs::read(&duck).unwrap();
    assert!(
        idx.len() > 16 << 10 && duck_bytes.len() > 16 << 10 && vec_bytes.len() > 64 + (16 << 10),
        "a store is too small to measure ({}, {}, {})",
        idx.len(),
        vec_bytes.len(),
        duck_bytes.len()
    );
    // The vector file is created with room for more slots than are written: the unwritten tail
    // is zeros (a plaintext tail of all zeros shows nothing), so the measure covers the body up
    // to its last non-zero byte, the slots that hold records.
    let body = &vec_bytes[64..];
    let body = &body[..body.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1)];
    assert!(body.len() > 16 << 10, "only {} bytes of vector records", body.len());
    let (e_idx, e_vec, e_duck) = (entropy(&idx), entropy(body), entropy(&duck_bytes));
    println!(
        "entropy bits/byte: index.db {e_idx:.4}, {} body {e_vec:.4}, tabular.duckdb {e_duck:.4}",
        vectors.display()
    );
    assert!(e_idx > 7.5, "index.db entropy {e_idx}");
    assert!(e_vec > 7.5, "vector file entropy {e_vec}");
    assert!(e_duck > 7.5, "tabular.duckdb entropy {e_duck}");

    // Owner-only modes, on every file and directory the node left (the test made none in it).
    #[cfg(unix)]
    assert_private_modes(&home);

    // Local log lines: no passage text (the questions carried no marker, so none can come
    // from them).
    let stderr = String::from_utf8_lossy(&stderr).to_string();
    for (kind, m) in CONTENT {
        assert!(
            !stderr.to_lowercase().contains(&m.to_lowercase()),
            "the {kind} marker reached the node's local log lines:\n{stderr}"
        );
    }

    // ---- the control: the same scenario without a key
    let home2 = root.path().join("home_plain");
    let err = Stderr::capture(root.path().join("stderr_plain.log"));
    let mut mid = Vec::new();
    scenario(&home2, &data, None, &scratch, &mut || {
        mid = scan(&[&home2], &content);
    });
    drop(err);
    for (kind, marker) in CONTENT {
        if matches!(kind, "txt" | "md" | "code") {
            continue; // never copied into the index, see the header
        }
        assert!(
            mid.iter().any(|h| h.label.starts_with(&format!("{kind} {marker} as"))),
            "the control does not find the {kind} marker: the scenario does not exercise that store\n{}",
            describe(&mid)
        );
    }
    println!("control hits:\n{}", describe(&mid));
    let d = std::fs::read(home2.join("index/tabular.duckdb")).unwrap();
    for (kind, marker) in [("csv_big cell", C_BIG_CELL), ("csv_big header", C_BIG_HDR)] {
        assert!(
            contains(&d, marker.as_bytes()),
            "the control's tabular.duckdb does not hold the {kind} marker in clear"
        );
    }
    let plain_idx = std::fs::read(home2.join("index/index.db")).unwrap();
    assert!(plain_idx.starts_with(b"SQLite format 3\0"), "the control's index.db is not plain SQLite");
    let plain_names = scan(&[&home2], &names);
    assert!(!plain_names.is_empty(), "the control does not find a name marker anywhere in its home");
}
