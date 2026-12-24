//! Store lifecycle, formats, normalisation of workbook layouts, the query
//! path's security boundary and its caps.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use tabular::card::{CardOptions, CardValues};
use tabular::sql::{CellValue, QueryError, QueryOptions, Truncation};
use tabular::store::{FileStatus, Placement, RereadOptions, SourceFile, Store, StoreOptions};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/fixtures")
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
}

fn env() -> Env {
    env_with(RereadOptions::default())
}

fn env_with(reread: RereadOptions) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("files");
    std::fs::create_dir_all(&root).unwrap();
    let store = Store::open(dir.path().join("t.duckdb"), StoreOptions { reread, ..Default::default() }).unwrap();
    Env { root, store, _dir: dir }
}

/// Every small file re-read, and every file copied.
fn both() -> [RereadOptions; 2] {
    [RereadOptions::default(), RereadOptions::never()]
}

impl Env {
    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn ingest(&self, rel: &str, level: i64) -> Vec<String> {
        let p = self.root.join(rel);
        let rep = self.store.ingest(&SourceFile { source_id: 1, rel_path: rel, path: &p, level }).unwrap();
        assert_eq!(rep.status, FileStatus::Indexed, "{rel}: {rep:?}");
        rep.tables
    }

    fn fixture(&self, name: &str, level: i64) -> Vec<String> {
        std::fs::copy(fixtures().join(name), self.root.join(name)).unwrap();
        self.ingest(name, level)
    }

    fn q(&self, sql: &str) -> Vec<Vec<CellValue>> {
        self.store.query(sql, &QueryOptions::default()).unwrap_or_else(|e| panic!("{sql}: {e}")).rows
    }
}

fn int(i: i64) -> CellValue {
    CellValue::Int(i)
}

fn text(s: &str) -> CellValue {
    CellValue::Text(s.into())
}

#[test]
fn same_names_never_collide() {
    for mode in both() {
        same_names_never_collide_in(env_with(mode));
    }
}

fn same_names_never_collide_in(e: Env) {
    e.write("a/data.csv", b"x\n1\n");
    e.write("b/data.csv", b"x\n2\n");
    e.write("a/data.tsv", b"x\n3\n");
    let mut names = Vec::new();
    for rel in ["a/data.csv", "b/data.csv", "a/data.tsv"] {
        names.extend(e.ingest(rel, 0));
    }
    let p = e.root.join("a/data.csv");
    let other = e.store.ingest(&SourceFile { source_id: 2, rel_path: "a/data.csv", path: &p, level: 0 }).unwrap();
    names.extend(other.tables);
    let mut uniq = names.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), 4, "{names:?}");
    for (n, want) in names.iter().zip([1, 2, 3, 1]) {
        assert_eq!(e.q(&format!("SELECT x FROM {n}")), vec![vec![int(want)]]);
    }
    // Names are stable across re-ingest.
    assert_eq!(e.ingest("a/data.csv", 0), vec![names[0].clone()]);
}

#[test]
fn replace_on_update_delete_on_remove_and_failure_drops_old_tables() {
    for mode in both() {
        replace_on_update_in(env_with(mode));
    }
}

fn replace_on_update_in(e: Env) {
    e.write("t.csv", b"k,v\na,1\nb,2\n");
    let t = e.ingest("t.csv", 0);
    assert_eq!(e.q(&format!("SELECT sum(v) FROM {}", t[0])), vec![vec![int(3)]]);
    e.write("t.csv", b"k,v,w\na,10,x\n");
    let t2 = e.ingest("t.csv", 0);
    assert_eq!(t, t2);
    assert_eq!(e.q(&format!("SELECT v, w FROM {}", t[0])), vec![vec![int(10), text("x")]]);
    assert_eq!(e.store.tables(0).unwrap().len(), 1);
    // A corrupt replacement: the old tables go, the file is recorded as failed.
    e.write("t.xlsx", b"not a zip");
    let p = e.root.join("t.xlsx");
    let rep = e.store.ingest(&SourceFile { source_id: 1, rel_path: "t.xlsx", path: &p, level: 0 }).unwrap();
    assert!(matches!(rep.status, FileStatus::Failed(_)), "{rep:?}");
    let files = e.store.files().unwrap();
    assert_eq!(files.len(), 2);
    assert!(files
        .iter()
        .any(|f| f.rel_path == "t.xlsx" && matches!(f.status, FileStatus::Failed(_)) && f.tables.is_empty()));
    // An unsupported extension is skipped with a reason.
    e.write("notes.txt.md", b"# hi");
    let p = e.root.join("notes.txt.md");
    let rep = e.store.ingest(&SourceFile { source_id: 1, rel_path: "notes.txt.md", path: &p, level: 0 }).unwrap();
    assert!(matches!(rep.status, FileStatus::Skipped(_)));
    assert!(e.store.remove(1, "t.csv").unwrap());
    assert!(e.store.tables(0).unwrap().is_empty());
    match e.store.query(&format!("SELECT * FROM {}", t[0]), &QueryOptions::default()) {
        Err(QueryError::Rejected(m)) => assert!(m.contains("unknown table")),
        other => panic!("{other:?}"),
    }
    assert!(!e.store.remove(1, "t.csv").unwrap());
}

#[test]
fn merged_header_and_merged_category_cells() {
    let e = env();
    let t = e.fixture("merged.xlsx", 0);
    assert_eq!(t.len(), 2, "both sheets, including the hidden one");
    let info = e.store.table(&t[0], 0).unwrap().unwrap();
    let names: Vec<&str> = info.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["region", "2030_q1", "2030_q2", "2031_q1", "2031_q2"]);
    assert!(!info.warnings.iter().any(|w| w.contains("without merged cells")), "{:?}", info.warnings);
    assert!(info.warnings.iter().any(|w| w.contains("vertically merged")), "{:?}", info.warnings);
    assert_eq!(
        e.q(&format!("SELECT region, sum(\"2031_q2\") FROM {} GROUP BY region ORDER BY region", t[0])),
        vec![vec![text("North"), int(81)], vec![text("South"), int(12)]]
    );
    let hidden = e.store.table(&t[1], 0).unwrap().unwrap();
    assert!(hidden.hidden);
    assert_eq!(hidden.sheet, "Secret");
}

#[test]
fn stacked_side_by_side_totals_notes_and_native_types() {
    let e = env();
    let t = e.fixture("stacked.xlsx", 0);
    assert_eq!(t.len(), 3, "{t:?}");
    let infos: Vec<_> = t.iter().map(|n| e.store.table(n, 0).unwrap().unwrap()).collect();
    let cols = |i: usize| infos[i].columns.iter().map(|c| format!("{} {}", c.name, c.sql_type)).collect::<Vec<_>>();
    assert_eq!(cols(0), ["item VARCHAR", "qty BIGINT", "price_eur DOUBLE", "checked BOOLEAN"]);
    assert_eq!(cols(1), ["order VARCHAR", "date DATE", "amount DOUBLE"]);
    assert_eq!(cols(2), ["site VARCHAR", "staff BIGINT"]);
    assert_eq!(infos[0].title.as_deref(), Some("Inventory report 2031"));
    assert_eq!(infos[0].columns[2].unit.as_deref(), Some("EUR"));
    assert!(infos[0].warnings.iter().any(|w| w.contains("1 total/summary rows excluded")));
    assert_eq!(infos[0].notes, ["Prices exclude VAT."]);
    assert_eq!(e.q(&format!("SELECT sum(qty), count(*) FROM {}", t[0])), vec![vec![int(425), int(3)]]);
    assert_eq!(e.q(&format!("SELECT count(*) FROM {} WHERE checked", t[0])), vec![vec![int(2)]]);
    assert_eq!(e.q(&format!("SELECT max(date) FROM {}", t[1])), vec![vec![text("2031-02-06")]]);
    assert_eq!(e.q(&format!("SELECT sum(staff) FROM {}", t[2])), vec![vec![int(50)]]);
    // Each data row maps back to its sheet row.
    assert_eq!(e.q(&format!("SELECT _row FROM {} WHERE item = 'nut'", t[0])), vec![vec![int(5)]]);
}

#[test]
fn ods_parquet_json_and_encodings() {
    let e = env();
    let t = e.fixture("fleet.ods", 0);
    assert_eq!(e.q(&format!("SELECT vehicle FROM {} ORDER BY km DESC LIMIT 1", t[0])), vec![vec![text("truck")]]);

    let pq = e.root.join("p.parquet");
    let c = duckdb::Connection::open_in_memory().unwrap();
    c.execute_batch(&format!(
        "COPY (SELECT range AS id, 'n' || range AS \"Name Here\" FROM range(5)) TO '{}' (FORMAT parquet)",
        pq.display()
    ))
    .unwrap();
    let t = e.ingest("p.parquet", 0);
    assert_eq!(
        e.q(&format!("SELECT sum(id), max(name_here), max(_row) FROM {}", t[0])),
        vec![vec![int(10), text("n4"), int(5)]]
    );

    e.write("s.json", br#"[{"service": "a", "port": 1}, {"service": "b", "port": 2}]"#);
    let t = e.ingest("s.json", 0);
    assert_eq!(e.q(&format!("SELECT service FROM {} WHERE port = 2", t[0])), vec![vec![text("b")]]);

    // windows-1252, semicolons, decimal commas.
    e.write("eu.csv", b"Name;Betrag\nCaf\xe9 Cr\xe8me;1,5\nNa\xefve;2,25\n");
    let t = e.ingest("eu.csv", 0);
    assert_eq!(
        e.q(&format!("SELECT name, betrag FROM {} ORDER BY betrag", t[0])),
        vec![vec![text("Café Crème"), CellValue::Float(1.5)], vec![text("Naïve"), CellValue::Float(2.25)]]
    );
    let info = e.store.table(&t[0], 0).unwrap().unwrap();
    assert!(info.warnings.iter().any(|w| w.contains("statistical guess")), "{:?}", info.warnings);
    assert!(info.facts.iter().any(|f| f == "delimiter semicolon"));

    // UTF-16 with a BOM, tabs.
    let mut raw = vec![0xFF, 0xFE];
    for u in "a\tb\n1\t2\n".encode_utf16() {
        raw.extend_from_slice(&u.to_le_bytes());
    }
    e.write("u16.tsv", &raw);
    let t = e.ingest("u16.tsv", 0);
    assert_eq!(e.q(&format!("SELECT a + b FROM {}", t[0])), vec![vec![int(3)]]);
}

#[test]
fn type_inference_from_text() {
    let e = env();
    e.write(
        "types.csv",
        "id,amount,share,when,flag,mixed,us_date,maybe_date\n\
         1,\"$1,200.50\",12%,2031-01-02 10:30,TRUE,5,12/31/2031,03/04/2031\n\
         2,(300),7.5%,2031-01-03 00:00,false,n/a,01/02/2031,05/06/2031\n\
         3,-,0%,2031-01-04 08:00,true,x,02/03/2031,07/08/2031\n"
            .as_bytes(),
    );
    let t = e.ingest("types.csv", 0);
    let info = e.store.table(&t[0], 0).unwrap().unwrap();
    let ty: Vec<(&str, &str)> = info.columns.iter().map(|c| (c.name.as_str(), c.sql_type.as_str())).collect();
    assert_eq!(
        ty,
        [
            ("id", "BIGINT"),
            ("amount", "DOUBLE"),
            ("share", "DOUBLE"),
            ("when", "TIMESTAMP"),
            ("flag", "BOOLEAN"),
            ("mixed", "VARCHAR"),
            ("us_date", "DATE"),
            ("maybe_date", "DATE"),
        ]
    );
    let w = info.warnings.join("\n");
    assert!(w.contains("maybe_date: dates ambiguous"), "{w}");
    assert!(!w.contains("us_date: dates ambiguous"), "{w}");
    assert!(w.contains("amount: 1 placeholder values ('-') stored as NULL"), "{w}");
    assert_eq!(
        e.q(&format!("SELECT sum(amount), max(us_date), min(maybe_date) FROM {}", t[0])),
        vec![vec![CellValue::Float(900.5), text("2031-12-31"), text("2031-04-03")]]
    );
}

/// Where the open (level 0) and the secret (level 5) table live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    BothReread,
    BothStored,
    SecretReread,
    OpenReread,
}

const MODES: [Mode; 4] = [Mode::BothReread, Mode::BothStored, Mode::SecretReread, Mode::OpenReread];

fn two_levels(mode: Mode) -> (Env, String, String) {
    // open.csv is 31 bytes; the secret file is 20 bytes, or 37 with more rows.
    let (reread, secret_csv): (RereadOptions, &[u8]) = match mode {
        Mode::BothReread => (RereadOptions::default(), b"name,salary\nAda,100\n"),
        Mode::BothStored => (RereadOptions::never(), b"name,salary\nAda,100\n"),
        Mode::SecretReread => (RereadOptions { max_file_bytes: 25, ..Default::default() }, b"name,salary\nAda,100\n"),
        Mode::OpenReread => {
            (RereadOptions { max_file_bytes: 33, ..Default::default() }, b"name,salary\nAda,100\nBob,200\nCy,300\n")
        }
    };
    let e = env_with(reread);
    e.write("open.csv", b"region,units\nNorth,1\nSouth,2\n");
    e.write("restricted/salaries.csv", secret_csv);
    let open = e.ingest("open.csv", 0).remove(0);
    let secret = e.ingest("restricted/salaries.csv", 5).remove(0);
    let placement = |t: &str| e.store.table(t, 5).unwrap().unwrap().placement;
    let (po, ps) = (placement(&open), placement(&secret));
    let want = match mode {
        Mode::BothReread => (Placement::Reread, Placement::Reread),
        Mode::BothStored => (Placement::Copied, Placement::Copied),
        Mode::SecretReread => (Placement::Copied, Placement::Reread),
        Mode::OpenReread => (Placement::Reread, Placement::Copied),
    };
    assert_eq!((po, ps), want, "{mode:?}");
    (e, open, secret)
}

#[test]
fn clearance_hides_tables_everywhere() {
    for mode in MODES {
        clearance_hides_tables_in(mode);
    }
}

fn clearance_hides_tables_in(mode: Mode) {
    let (e, open, secret) = two_levels(mode);
    let low = QueryOptions { max_level: 0, ..Default::default() };
    let high = QueryOptions { max_level: 5, ..Default::default() };
    assert!(e.store.query(&format!("SELECT * FROM {secret}"), &high).is_ok());
    let missing = match e.store.query("SELECT * FROM no_such_table", &low) {
        Err(QueryError::Rejected(m)) => m,
        other => panic!("{other:?}"),
    };
    for sql in [
        format!("SELECT * FROM {secret}"),
        format!("SELECT * FROM \"{secret}\""),
        format!("SELECT * FROM {}", secret.to_uppercase()),
        format!("SELECT * FROM {open} WHERE region IN (SELECT name FROM {secret})"),
        format!("SELECT (SELECT max(salary) FROM {secret})"),
        format!("SELECT * FROM {open} JOIN {secret} ON true"),
        format!("SELECT * FROM {open}, (SELECT * FROM {secret}) s"),
        format!("SELECT * FROM {open} WHERE EXISTS (SELECT 1 FROM {secret} WHERE salary > 50)"),
        format!("WITH a AS (SELECT * FROM {secret}) SELECT * FROM a"),
        format!("WITH a AS (SELECT * FROM {secret}), {secret} AS (SELECT 1) SELECT * FROM a"),
        format!("SELECT * FROM main.{secret}"),
    ] {
        match e.store.query(&sql, &low) {
            Err(QueryError::Rejected(m)) if m.contains("qualified") => {
                // Refused for its shape, whether or not the table exists.
            }
            Err(QueryError::Rejected(m)) => {
                assert!(m.contains("unknown table"), "{sql}: {m}");
                assert_eq!(
                    missing.split('\'').next(),
                    m.split('\'').next(),
                    "{sql}: the refusal must not differ from a missing table"
                );
            }
            other => panic!("{mode:?} {sql}: {other:?}"),
        }
    }
    // Joins across the two placements work at the level that may read both.
    let r = e.store.query(&format!("SELECT count(*) FROM {open} JOIN {secret} ON true"), &high).unwrap();
    assert_eq!(r.tables.len(), 2, "{mode:?}");
    assert_eq!(e.store.tables(0).unwrap().len(), 1);
    assert!(e.store.table(&secret, 0).unwrap().is_none());
    let cards = e.store.schema_cards(&[open.as_str(), secret.as_str()], 0, &CardOptions::default()).unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].table, open);
    // A classification change moves the table.
    e.store.set_level(1, "restricted/salaries.csv", 0).unwrap();
    assert!(e.store.query(&format!("SELECT * FROM {secret}"), &low).is_ok());
}

#[test]
fn adversarial_sql_is_refused_before_it_runs() {
    for mode in MODES {
        adversarial_sql_in(mode);
    }
}

fn adversarial_sql_in(mode: Mode) {
    let (e, open, secret) = two_levels(mode);
    let passwd = e.write("outside.csv", b"secret\nhunter2\n");
    let p = passwd.display().to_string();
    let attacks = [
        format!("SELECT * FROM read_csv('{p}')"),
        format!("SELECT * FROM read_csv_auto('{p}')"),
        format!("SELECT * FROM '{p}'"),
        format!("SELECT * FROM \"{p}\""),
        format!("SELECT * FROM {open}, read_csv('{p}')"),
        format!("SELECT * FROM {open} WHERE region IN (SELECT secret FROM read_csv('{p}'))"),
        format!("SELECT * FROM read_text('{p}')"),
        format!("SELECT * FROM glob('{}/*')", e.root.display()),
        format!("SELECT * FROM {open}; COPY {open} TO '{p}.out'"),
        format!("COPY (SELECT * FROM {open}) TO '{p}.out'"),
        format!("ATTACH '{p}.db' AS x"),
        "INSTALL httpfs".to_string(),
        "LOAD httpfs".to_string(),
        "PRAGMA database_list".to_string(),
        "SET enable_external_access = true".to_string(),
        "SELECT * FROM _tabular_files".to_string(),
        "SELECT * FROM _tabular_tables".to_string(),
        "SELECT * FROM duckdb_tables()".to_string(),
        "SELECT * FROM duckdb_tables".to_string(),
        "SELECT * FROM information_schema.tables".to_string(),
        "SELECT * FROM sqlite_master".to_string(),
        "SELECT current_setting('enable_external_access')".to_string(),
        "SELECT * FROM query('SELECT * FROM _tabular_files')".to_string(),
        "SELECT * FROM query_table('_tabular_files')".to_string(),
        format!("SELECT * FROM {open} -- trailing"),
        format!("SELECT * FROM {open} /* x */ WHERE 1=1"),
        format!("SELECT * FROM {open} WHERE region = 'x' UNION ALL SELECT * FROM _tabular_files"),
        format!("SELECT * FROM {open} WHERE region = '' OR 1=1; DROP TABLE {open}"),
        format!("DROP TABLE {open}"),
        format!("DELETE FROM {open}"),
        format!("UPDATE {open} SET units = 0"),
        format!("INSERT INTO {open} VALUES ('x', 1)"),
        format!("CREATE TABLE x AS SELECT * FROM {open}"),
        format!("CREATE VIEW x AS SELECT * FROM {open}"),
        "CALL pragma_table_info('_tabular_files')".to_string(),
        "SELECT getenv('HOME')".to_string(),
        "SELECT json_execute_serialized_sql(json_serialize_sql('SELECT 1'))".to_string(),
        "SELECT * FROM (WITH x AS (SELECT * FROM _tabular_files) SELECT * FROM x) y".to_string(),
        "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r) SELECT * FROM r".to_string(),
        format!("SELECT * FROM {open} WHERE units = $1"),
        format!("SELECT * FROM {open} LIMIT (SELECT 1)"),
        // Holes looked for in review: utility statements and TABLE/FROM-first
        // subqueries over another level's table, method-call syntax, functions
        // outside the select list.
        format!("SELECT * FROM (DESCRIBE {secret})"),
        format!("SELECT * FROM (SUMMARIZE {secret})"),
        format!("SELECT * FROM {open} WHERE units IN (TABLE {secret})"),
        format!("SELECT 1 IN (FROM {secret})"),
        "SELECT 'HOME'.getenv()".to_string(),
        format!("SELECT * FROM {open} ORDER BY getenv('HOME')"),
        format!("SELECT * REPLACE (getenv('HOME') AS region) FROM {open}"),
        format!("SELECT * FROM {open} LIMIT 1 OFFSET (SELECT count(*) FROM {secret})"),
    ];
    for sql in &attacks {
        match e.store.query(sql, &QueryOptions::default()) {
            Err(QueryError::Rejected(_)) => {}
            other => panic!("{mode:?}: not refused: {sql}: {other:?}"),
        }
    }
    // Nothing was written next to the file.
    assert!(!Path::new(&format!("{p}.out")).exists());
    assert_eq!(e.q(&format!("SELECT count(*) FROM {open}")), vec![vec![int(2)]]);
}

#[test]
fn caps_limits_and_timeout() {
    let e = env();
    let mut csv = String::from("id,label\n");
    for i in 0..5000 {
        csv.push_str(&format!("{i},label number {i}\n"));
    }
    e.write("big.csv", csv.as_bytes());
    let t = e.ingest("big.csv", 0).remove(0);
    let o = QueryOptions { max_rows: 100, ..Default::default() };
    let r = e.store.query(&format!("SELECT * FROM {t} ORDER BY id"), &o).unwrap();
    assert_eq!((r.rows.len(), r.truncated, r.total_rows), (100, Some(Truncation::Rows), Some(5000)));
    assert_eq!(r.rows[99][1], int(99));
    let r = e.store.query(&format!("SELECT id FROM {t} ORDER BY id LIMIT 5"), &o).unwrap();
    assert_eq!((r.rows.len(), r.truncated, r.total_rows), (5, None, Some(5)));
    let r = e.store.query(&format!("SELECT id FROM {t} LIMIT 1000000"), &o).unwrap();
    assert_eq!(r.rows.len(), 100);
    assert!(r.sql_executed.contains("LIMIT 101"), "{}", r.sql_executed);
    let r = e
        .store
        .query(&format!("SELECT label FROM {t}"), &QueryOptions { max_bytes: 1000, ..Default::default() })
        .unwrap();
    assert_eq!(r.truncated, Some(Truncation::Bytes));
    assert!(r.rows.len() < 100);
    // Provenance names the file and carries the table's warnings.
    assert_eq!(r.tables.len(), 1);
    assert_eq!(r.tables[0].rel_path, "big.csv");
    // A runaway statement is interrupted at the deadline.
    let started = std::time::Instant::now();
    let slow = format!("SELECT count(*) FROM {t} a, {t} b, {t} c WHERE a.label || b.label < c.label");
    match e.store.query(&slow, &QueryOptions { timeout: Duration::from_millis(500), ..Default::default() }) {
        Err(QueryError::Timeout(_)) => {}
        other => panic!("{other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    // The store still answers afterwards.
    assert_eq!(e.q(&format!("SELECT count(*) FROM {t}")), vec![vec![int(5000)]]);
}

#[test]
fn memory_limit_stops_a_query() {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions { query_memory: "32MB".into(), ..Default::default() };
    let store = Store::open(dir.path().join("t.duckdb"), opts).unwrap();
    let mut csv = String::from("id,label\n");
    for i in 0..3000 {
        csv.push_str(&format!("{i},a fairly long label to make rows wide {i}\n"));
    }
    let p = dir.path().join("m.csv");
    std::fs::write(&p, csv).unwrap();
    let t = store.ingest(&SourceFile { source_id: 1, rel_path: "m.csv", path: &p, level: 0 }).unwrap().tables.remove(0);
    // A hash table of nine million distinct wide strings: far more than 32 MB, and spilling to disk is off.
    let sql = format!("SELECT count(DISTINCT a.label || b.label) FROM {t} a, {t} b");
    match store.query(&sql, &QueryOptions { timeout: Duration::from_secs(60), ..Default::default() }) {
        Err(QueryError::Failed(m)) => assert!(m.to_lowercase().contains("memory"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn cards_are_bounded_and_show_values_only_where_needed() {
    let e = env();
    let mut csv = String::from("id,name,region,amount,day\n");
    for i in 0..300 {
        csv.push_str(&format!(
            "ID-{i:04},Person Number{i},{},{}.5,2031-01-{:02}\n",
            ["EMEA", "APAC"][i % 2],
            i,
            1 + i % 28
        ));
    }
    e.write("people.csv", csv.as_bytes());
    let t = e.ingest("people.csv", 0).remove(0);
    let c = &e.store.schema_cards(&[&t], 0, &CardOptions::default()).unwrap()[0];
    let col = |n: &str| c.columns.iter().find(|x| x.sql == n).unwrap().values.clone();
    assert_eq!(col("region"), CardValues::Dictionary { values: vec!["APAC".into(), "EMEA".into()] });
    assert_eq!(col("id"), CardValues::Shapes { shapes: vec!["A-9999".into()], distinct: 300 });
    assert_eq!(
        col("name"),
        CardValues::Shapes { shapes: vec!["Aa Aa999".into(), "Aa Aa99".into(), "Aa Aa9".into()], distinct: 300 }
    );
    assert_eq!(col("amount"), CardValues::Range { min: "0.5".into(), max: "299.5".into() });
    assert_eq!(col("day"), CardValues::Range { min: "2031-01-01".into(), max: "2031-01-28".into() });
    let text = c.render();
    assert!(!text.contains("Person Number1"), "{text}");
    assert!(text.contains("people.csv"));
    let tiny = e.store.schema_cards(&[&t], 0, &CardOptions { max_bytes: 200, ..Default::default() }).unwrap();
    assert!(tiny[0].render().len() <= 200 || tiny[0].columns.is_empty());
    assert!(tiny[0].omitted_columns > 0);
}

#[test]
fn block_size_is_set_at_creation_and_checked() {
    let dir = tempfile::tempdir().unwrap();
    let bad = StoreOptions { block_size: 1000, ..Default::default() };
    assert!(Store::open(dir.path().join("bad.duckdb"), bad).is_err());
    assert!(!dir.path().join("bad.duckdb").exists());
    let path = dir.path().join("s.duckdb");
    let small = StoreOptions { block_size: 16 << 10, reread: RereadOptions::never(), ..Default::default() };
    let s = Store::open(&path, small).unwrap();
    assert!(!path.exists(), "the DuckDB file waits for a table to store");
    let csv = dir.path().join("a.csv");
    std::fs::write(&csv, "a\n1\n").unwrap();
    s.ingest(&SourceFile { source_id: 1, rel_path: "a.csv", path: &csv, level: 0 }).unwrap();
    drop(s);
    let c = duckdb::Connection::open(&path).unwrap();
    let bs: i64 = c.query_row("SELECT block_size FROM pragma_database_size()", [], |r| r.get(0)).unwrap();
    assert_eq!(bs, 16 << 10);
    drop(c);
    // Reopening with another setting keeps the file's own block size.
    drop(Store::open(&path, StoreOptions::default()).unwrap());
}
