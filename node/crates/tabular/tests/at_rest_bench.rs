//! Keyed against unkeyed on a large CSV, one mode per process so the peak memory is its own:
//! `AT_REST_BENCH_DIR=<dir> AT_REST_BENCH_KEY=0|1 cargo test --release --test at_rest_bench -- --ignored --nocapture`
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::path::PathBuf;
use std::time::Instant;

use secrets::StoreKey;
use tabular::sql::QueryOptions;
use tabular::store::{SourceFile, Store, StoreOptions};

#[test]
#[ignore = "measurement, not a check"]
fn measure() {
    let dir = PathBuf::from(std::env::var("AT_REST_BENCH_DIR").expect("AT_REST_BENCH_DIR"));
    let keyed = std::env::var("AT_REST_BENCH_KEY").is_ok_and(|v| v == "1");
    let csv = dir.join("bench.csv");
    if !csv.exists() {
        let mut s = String::from("id,region,product,units,price,note\n");
        for i in 0..200_000u64 {
            let h = i.wrapping_mul(2654435761) % 100_003;
            s.push_str(&format!(
                "{i},R{},P{},{},{}.{:02},order {h} for customer {} note {}\n",
                h % 12,
                h % 340,
                h % 97,
                h % 500,
                h % 100,
                h % 5000,
                i % 13
            ));
        }
        std::fs::write(&csv, s).unwrap();
    }
    let store_dir = dir.join(if keyed { "keyed" } else { "plain" });
    let _ = std::fs::remove_dir_all(&store_dir);
    std::fs::create_dir_all(&store_dir).unwrap();
    let key = keyed.then(|| StoreKey::from_bytes([7; 32]));
    let store = Store::open(store_dir.join("t.duckdb"), StoreOptions { key, ..Default::default() }).unwrap();
    let t = Instant::now();
    let rep = store.ingest(&SourceFile { source_id: 1, rel_path: "bench.csv", path: &csv, level: 0 }).unwrap();
    let ingest = t.elapsed();
    store.checkpoint().unwrap();
    let table = rep.tables[0].clone();
    let sqls: Vec<String> = (0..50)
        .map(|i| match i % 5 {
            0 => format!("SELECT region, sum(units), avg(price) FROM {table} WHERE units > {} GROUP BY region", i % 90),
            1 => format!("SELECT count(*) FROM {table} WHERE product = 'P{}'", i * 7 % 340),
            2 => format!(
                "SELECT product, sum(units * price) AS v FROM {table} GROUP BY product ORDER BY v DESC LIMIT 10"
            ),
            3 => format!("SELECT * FROM {table} WHERE id = {}", i * 3571),
            _ => format!("SELECT count(*) FROM {table} WHERE note LIKE '%customer {}%'", i * 11 % 5000),
        })
        .collect();
    let mut lat: Vec<f64> = sqls
        .iter()
        .map(|q| {
            let t = Instant::now();
            store.query(q, &QueryOptions::default()).unwrap();
            t.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let size = |p: PathBuf| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    println!(
        "RESULT keyed={keyed} source={} duckdb={} registry={} ingest_s={:.2} q_p50_ms={:.1} q_p95_ms={:.1}",
        size(csv.clone()),
        size(store_dir.join("t.duckdb")),
        size(store_dir.join("t.registry.sqlite")),
        ingest.as_secs_f64(),
        lat[24],
        lat[47]
    );
}
