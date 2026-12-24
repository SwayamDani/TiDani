//! Benchmarks for the index store (not shipped). See the crate README for the
//! design choices they informed.

mod chunk;
mod corpus;
mod gates;
mod queries;
mod rank;
mod tantivy_proto;
mod variants;
mod vectors;

use std::path::PathBuf;

/// Memory accounting: a counting global allocator for the Rust heap, SQLite's
/// own allocator statistics, and the kernel's view of the process.
pub mod mem {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub struct Counting;
    static CUR: AtomicUsize = AtomicUsize::new(0);
    static PEAK: AtomicUsize = AtomicUsize::new(0);

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            let p = System.alloc(l);
            if !p.is_null() {
                let c = CUR.fetch_add(l.size(), Ordering::Relaxed) + l.size();
                PEAK.fetch_max(c, Ordering::Relaxed);
            }
            p
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            System.dealloc(p, l);
            CUR.fetch_sub(l.size(), Ordering::Relaxed);
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
            let q = System.realloc(p, l, n);
            if !q.is_null() {
                if n > l.size() {
                    let c = CUR.fetch_add(n - l.size(), Ordering::Relaxed) + n - l.size();
                    PEAK.fetch_max(c, Ordering::Relaxed);
                } else {
                    CUR.fetch_sub(l.size() - n, Ordering::Relaxed);
                }
            }
            q
        }
    }

    pub struct Snapshot {
        pub rss_kib: u64,
        pub hwm_kib: u64,
        pub heap: usize,
        pub heap_peak: usize,
        pub sqlite: i64,
        pub sqlite_peak: i64,
    }

    fn status(key: &str) -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .unwrap_or_default()
            .lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
            .unwrap_or(0)
    }

    /// Current figures; resets the heap peak so the next snapshot's peak
    /// covers only what happened in between.
    pub fn snapshot() -> Snapshot {
        let s = Snapshot {
            rss_kib: status("VmRSS:"),
            hwm_kib: status("VmHWM:"),
            heap: CUR.load(Ordering::Relaxed),
            heap_peak: PEAK.load(Ordering::Relaxed),
            sqlite: unsafe { rusqlite::ffi::sqlite3_memory_used() },
            sqlite_peak: unsafe { rusqlite::ffi::sqlite3_memory_highwater(1) },
        };
        PEAK.store(CUR.load(Ordering::Relaxed), Ordering::Relaxed);
        s
    }

    impl std::fmt::Display for Snapshot {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "RSS {:.1} MiB (peak {:.1}), Rust heap {:.1} MiB (peak since last {:.1}), SQLite heap {:.1} MiB (peak since last {:.1})",
                self.rss_kib as f64 / 1024.0,
                self.hwm_kib as f64 / 1024.0,
                self.heap as f64 / 1048576.0,
                self.heap_peak as f64 / 1048576.0,
                self.sqlite as f64 / 1048576.0,
                self.sqlite_peak as f64 / 1048576.0
            )
        }
    }
}

#[global_allocator]
static ALLOC: mem::Counting = mem::Counting;

static KEY: std::sync::OnceLock<Option<secrets::StoreKey>> = std::sync::OnceLock::new();

/// The key the stores of this run use: `--key` turns encryption at rest on
/// (a fixed key: the measurements compare costs, not secrets).
pub(crate) fn bench_key() -> Option<secrets::StoreKey> {
    KEY.get().cloned().flatten()
}

pub(crate) fn cli_arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

const USAGE: &str = "usage: index-bench <command> [options]
  make-corpus --out DIR [--chunks N]             write a real-text corpus (default 100000 chunks)
  variants    --corpus DIR --work DIR [--chunks N] [--class C]
                                                 FTS5 detail levels, tf buckets, forward lists, term_band
  build       --corpus DIR --db PATH [--chunks N] ingest one file per transaction; sizes and write costs
  query       --corpus DIR --db PATH [--chunks N] [--secs S]
                                                 steady latency, latency right after updates, under ingestion
  delete-half --db PATH --work DIR               delete every other file on a copy, then compact
  memory      --corpus DIR --db PATH [--chunks N] memory after queries and updates (run in a fresh process)
  rank-eval   --work DIR                         nDCG@10 on BEIR sets: exact tf vs binary vs bucketed BM25
  tantivy     --corpus DIR --work DIR [--chunks N]
                                                 the Tantivy prototype: size, add/delete cost, latency, deletes
  vec-recall  --emb DIR [--seed S] [--threads T] recall@10/@50 vs float32 exact: Hamming, asymmetric bits, int8 rescoring
  vec-judged  --beir DIR [--sets a,b] [--seed S]  nDCG@10, R@10, R@100 on BEIR judgments: float32 vs bits vs int8 tiers
  vec-latency [--sizes A,B,C] [--queries Q] [--repeats R]
                                                 single-thread scan latency with a level mask (synthetic codes)
  (any command) --key                            encrypt the store at rest (build, query, memory, vec-size)
  vec-size    --corpus DIR --db PATH [--chunks N] [--int8] [--int8-dims D]
                                                 store with vectors: bytes per slot, whole-store ratio, search latency";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let _ = KEY.set(args.iter().any(|a| a == "--key").then(|| secrets::StoreKey::from_bytes([0x5a; 32])));
    match args.get(1).map(String::as_str).unwrap_or("help") {
        "make-corpus" => {
            let out = PathBuf::from(cli_arg(&args, "--out").expect("--out DIR"));
            let n: usize = cli_arg(&args, "--chunks").unwrap_or("100000".into()).parse().unwrap();
            let repo = PathBuf::from(
                cli_arg(&args, "--repo").unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/../../..").into()),
            );
            let stats = corpus::make(&corpus::Sources::defaults(&repo), &out, n).unwrap();
            for (class, (files, chars, chunks)) in stats {
                println!("{class}\tfiles {files}\tchars {chars}\tchunks~ {chunks}");
            }
        }
        "variants" => variants::run(&args),
        "build" => gates::build(&args),
        "query" => gates::query(&args),
        "delete-half" => gates::delete_half(&args),
        "memory" => gates::memory(&args),
        "qprof" => gates::qprof(&args),
        "rank-eval" => rank::run(&args),
        "tantivy" => tantivy_proto::run(&args),
        "vec-recall" => vectors::recall(&args),
        "vec-latency" => vectors::latency(&args),
        "vec-size" => vectors::size(&args),
        "vec-judged" => vectors::judged(&args),
        _ => eprintln!("{USAGE}"),
    }
}
