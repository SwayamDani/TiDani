//! The worker process: streamed results match in-process conversion, and
//! timeouts, the heap ceiling, crashes, hostile output and corrupted
//! inputs all end in an outcome without hanging or panicking the parent.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use convert::isolate::{convert_isolated, Limits, WorkerCommand};
use convert::{convert_bytes, convert_file, Collected, FailureKind, Options, Outcome, SkipReason};

fn worker(hook: Option<&str>) -> WorkerCommand {
    WorkerCommand {
        program: PathBuf::from(env!("CARGO_BIN_EXE_convert-worker")),
        args: vec!["worker".into()],
        env: hook.map(|h| vec![("CONVERT_WORKER_TEST_HOOK".to_string(), h.to_string())]).unwrap_or_default(),
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn tmp(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("convert-isolation");
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

fn limits(timeout_ms: u64, mem: u64) -> Limits {
    Limits { timeout: Duration::from_millis(timeout_ms), memory_bytes: mem }
}

#[test]
fn isolated_matches_in_process() {
    for name in [
        "rich.docx",
        "rich.pptx",
        "columns.pdf",
        "message.eml",
        "book.xlsx",
        "rich.odt",
        "scan_only.pdf",
        "encrypted.docx",
    ] {
        let p = fixture(name);
        let mut a = Collected::default();
        let oa = convert_file(&p, &Options::default(), &mut a);
        let mut b = Collected::default();
        let ob = convert_isolated(&worker(None), &p, &Options::default(), &limits(30_000, 512 << 20), &mut b);
        assert_eq!(oa, ob, "{name}");
        assert_eq!(a.text, b.text, "{name}");
        assert_eq!(a.elements, b.elements, "{name}");
    }
}

#[test]
fn large_text_streams_in_pieces() {
    let p = tmp("big.txt");
    let para = "word ".repeat(200) + "\n\n";
    std::fs::write(&p, para.repeat(3000)).unwrap(); // about 3 MB
    struct Count {
        pieces: usize,
        bytes: usize,
        largest: usize,
    }
    impl convert::Sink for Count {
        fn text(&mut self, piece: &str) -> Result<(), convert::SinkError> {
            self.pieces += 1;
            self.bytes += piece.len();
            self.largest = self.largest.max(piece.len());
            Ok(())
        }
        fn element(&mut self, _: convert::document::Element) -> Result<(), convert::SinkError> {
            Ok(())
        }
    }
    let mut c = Count { pieces: 0, bytes: 0, largest: 0 };
    let o = convert_isolated(&worker(None), &p, &Options::default(), &limits(30_000, 512 << 20), &mut c);
    assert!(matches!(o, Outcome::Converted { .. }), "{o:?}");
    assert_eq!(c.bytes, para.len() * 3000);
    assert!(c.pieces >= 3 && c.largest <= 1 << 20, "{} pieces, largest {}", c.pieces, c.largest);
}

#[test]
fn timeout_kills_the_worker() {
    let t = Instant::now();
    let o = convert_isolated(
        &worker(Some("stall")),
        &fixture("rich.docx"),
        &Options::default(),
        &limits(500, 512 << 20),
        &mut Collected::default(),
    );
    assert!(matches!(o, Outcome::Failed { kind: FailureKind::Timeout, .. }), "{o:?}");
    assert!(t.elapsed() < Duration::from_secs(5), "took {:?}", t.elapsed());
}

#[test]
fn heap_ceiling_stops_the_worker() {
    let p = tmp("forty_mb.txt");
    std::fs::write(&p, "abcdefgh\n".repeat(40 << 20 >> 3)).unwrap();
    let o =
        convert_isolated(&worker(None), &p, &Options::default(), &limits(30_000, 16 << 20), &mut Collected::default());
    assert!(matches!(o, Outcome::Failed { kind: FailureKind::MemoryCeiling, .. }), "{o:?}");
    // A file that can be read but not decoded within the ceiling: the
    // allocator refuses a later allocation and the worker aborts.
    let q = tmp("twelve_mb.txt");
    std::fs::write(&q, "abcdefgh\n".repeat(12 << 20 >> 3)).unwrap();
    let o =
        convert_isolated(&worker(None), &q, &Options::default(), &limits(30_000, 20 << 20), &mut Collected::default());
    match &o {
        Outcome::Failed { kind: FailureKind::MemoryCeiling, error, .. } => {
            assert!(error.contains("went over"), "{error}")
        }
        other => panic!("{other:?}"),
    }
    // The same file under a generous ceiling converts.
    let o =
        convert_isolated(&worker(None), &p, &Options::default(), &limits(60_000, 1 << 30), &mut Collected::default());
    assert!(matches!(o, Outcome::Converted { .. }), "{o:?}");
}

#[test]
fn crashes_and_hostile_output_are_failures() {
    let p = fixture("rich.docx");
    let o = convert_isolated(
        &worker(Some("abort")),
        &p,
        &Options::default(),
        &limits(10_000, 512 << 20),
        &mut Collected::default(),
    );
    assert!(matches!(o, Outcome::Failed { kind: FailureKind::Crashed, .. }), "{o:?}");
    let o = convert_isolated(
        &worker(Some("garbage")),
        &p,
        &Options::default(),
        &limits(10_000, 512 << 20),
        &mut Collected::default(),
    );
    assert!(matches!(o, Outcome::Failed { kind: FailureKind::Protocol, .. }), "{o:?}");
    let t = Instant::now();
    let o = convert_isolated(
        &worker(Some("overrun")),
        &p,
        &Options::default(),
        &limits(20_000, 512 << 20),
        &mut Collected::default(),
    );
    assert!(matches!(o, Outcome::Failed { kind: FailureKind::Protocol, .. }), "{o:?}");
    assert!(t.elapsed() < Duration::from_secs(5), "a protocol violation kills the worker at once");
    let missing = WorkerCommand { program: PathBuf::from("/nonexistent/convert-worker"), args: vec![], env: vec![] };
    let o = convert_isolated(&missing, &p, &Options::default(), &Limits::default(), &mut Collected::default());
    assert!(matches!(o, Outcome::Failed { kind: FailureKind::Io, .. }), "{o:?}");
}

#[test]
fn sink_refusal_stops_the_worker() {
    let opts = Options { max_text_bytes: 1 << 30, ..Options::default() };
    struct Refuse;
    impl convert::Sink for Refuse {
        fn text(&mut self, _: &str) -> Result<(), convert::SinkError> {
            Err(convert::SinkError::TooLarge(10))
        }
        fn element(&mut self, _: convert::document::Element) -> Result<(), convert::SinkError> {
            Ok(())
        }
    }
    let o = convert_isolated(&worker(None), &fixture("rich.docx"), &opts, &limits(10_000, 512 << 20), &mut Refuse);
    assert!(matches!(o, Outcome::Skipped { reason: SkipReason::TooLarge, .. }), "{o:?}");
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    if name == "rich.ppt" {
        let gz = std::fs::read(fixture("rich.ppt.gz")).unwrap();
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut out).unwrap();
        return out;
    }
    std::fs::read(fixture(name)).unwrap()
}

/// Truncated and corrupted copies of every fixture: each ends in an
/// outcome, through the worker, within the timeout. In-process conversion
/// of the same inputs must not panic the caller either (converters catch
/// their own panics).
#[test]
fn corrupted_inputs_end_in_an_outcome() {
    let names = [
        "rich.docx",
        "rich.pptx",
        "rich.odt",
        "rich.odp",
        "rich.doc",
        "rich.ppt",
        "rich.rtf",
        "book.xlsx",
        "book.xls",
        "book.ods",
        "columns.pdf",
        "mixed_scan.pdf",
        "message.eml",
        "box.mbox",
        "encrypted.docx",
    ];
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    let started = Instant::now();
    for name in names {
        let bytes = fixture_bytes(name);
        let mut variants: Vec<(String, Vec<u8>)> = Vec::new();
        for frac in [1, 5, 9] {
            variants.push((format!("trunc{frac}"), bytes[..bytes.len() * frac / 10].to_vec()));
        }
        // Deterministic byte flips spread through the file.
        let mut state = 0x9E37_79B9_u32 ^ bytes.len() as u32;
        for k in 0..4 {
            let mut v = bytes.clone();
            for _ in 0..(8 << k) {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let i = state as usize % v.len();
                v[i] ^= (state >> 24) as u8 | 1;
            }
            variants.push((format!("flip{k}"), v));
        }
        for (tag, v) in variants {
            let ext = Path::new(name).extension().unwrap().to_str().unwrap();
            let p = tmp(&format!("{}.{tag}.{ext}", name.replace('.', "_")));
            std::fs::write(&p, &v).unwrap();
            let mut c = Collected::default();
            let o = convert_isolated(&worker(None), &p, &Options::default(), &limits(20_000, 512 << 20), &mut c);
            if let Outcome::Failed { kind, error, .. } = &o {
                assert!(
                    !matches!(kind, FailureKind::Protocol | FailureKind::Timeout),
                    "{name} {tag}: {kind:?} {error}"
                );
            }
            let (state_name, reason) = o.ledger();
            *seen.entry(format!("{state_name}:{reason}")).or_default() += 1;
            let mut c2 = Collected::default();
            let o2 = convert_bytes(&p, &v, &Options::default(), &mut c2);
            if !matches!(o, Outcome::Failed { kind: FailureKind::Crashed | FailureKind::MemoryCeiling, .. }) {
                assert_eq!(o, o2, "{name} {tag}: isolated and in-process disagree");
            }
        }
    }
    assert!(started.elapsed() < Duration::from_secs(120), "took {:?}", started.elapsed());
    eprintln!("corrupted-input outcomes: {seen:?}");
}

/// Deeply nested input (HTML elements, RTF groups, XML) must not overflow
/// the worker's stack.
#[test]
fn deep_nesting_is_survived() {
    let nest = |open: &str, close: &str, n: usize| format!("{}FACT-DEEP{}", open.repeat(n), close.repeat(n));
    let cases = [
        ("deep.html", format!("<html><body>{}</body></html>", nest("<div><span>", "</span></div>", 3000))),
        ("deep.rtf", format!("{{\\rtf1 {}}}", nest("{", "}", 100_000))),
        ("deep.xhtml", nest("<b>", "</b>", 3000)),
    ];
    for (name, text) in cases {
        let p = tmp(name);
        std::fs::write(&p, text.as_bytes()).unwrap();
        let mut c = Collected::default();
        let o = convert_isolated(&worker(None), &p, &Options::default(), &limits(30_000, 1 << 30), &mut c);
        match &o {
            Outcome::Converted { .. } => assert!(c.text.contains("FACT-DEEP"), "{name}"),
            Outcome::Failed { kind: FailureKind::Malformed, .. } => {} // RTF group cap
            other => panic!("{name}: {other:?}"),
        }
    }
    // html5ever's tree builder is quadratic in nesting depth (50 000
    // levels take minutes): the timeout is what contains it.
    let p = tmp("very_deep.html");
    std::fs::write(&p, nest("<div><span>", "</span></div>", 50_000)).unwrap();
    let o =
        convert_isolated(&worker(None), &p, &Options::default(), &limits(3_000, 1 << 30), &mut Collected::default());
    assert!(matches!(o, Outcome::Failed { kind: FailureKind::Timeout, .. } | Outcome::Converted { .. }), "{o:?}");
}
