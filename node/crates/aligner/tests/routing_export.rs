//! The node's routing export, from a real small index (the vendored tiny model): the v3
//! profile's level isolation, keying, opt-outs, centroids, rebuilds and size caps, and the
//! owner's `/egress` route.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aligner::ingestor::Ingestor;
use aligner::node::{Config, Node};
use aligner::paths::{key_of, resolve, Home};
use aligner::profile::{encode, Profile};
use relay::egress::{ProfileRequest, ProfileSource, RoutingConfig};
use relay::routing::{NodeProfileV3, ProfileBandV3, ProfileFrame};
use swarm_tokenizer::{filter_key, name_entries, Bloom, FilterKind};

const KEY: [u8; 32] = [7; 32];
const OTHER_KEY: [u8; 32] = [9; 32];

struct Fixture {
    _dir: tempfile::TempDir,
    data: PathBuf,
    node: Arc<Node>,
    ing: Arc<Ingestor>,
}

fn open_node(home: &Path) -> Arc<Node> {
    Arc::new(
        Node::open(Config {
            home: Home::at(home),
            model_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../embed/testdata/tiny"),
            worker: Some(convert::isolate::WorkerCommand {
                program: PathBuf::from(env!("CARGO_BIN_EXE_aligner")),
                args: vec!["convert-worker".into()],
                env: Vec::new(),
            }),
            query_threads: 1,
            tabular: false,
            sources_file: None,
            key: Some(secrets::StoreKey::from_bytes([42; 32])),
        })
        .unwrap(),
    )
}

fn wait(ing: &Arc<Ingestor>) {
    assert!(ing.wait_idle(Duration::from_secs(300)), "ingestion did not finish");
}

fn prose(i: usize, tag: &str) -> String {
    format!("Report {i} of the {tag} series: the ferry crossed the harbour at dawn and the clerk wrote down {tag}_marker_{i:03} in the log.\n")
}

/// `a` files at level A (`aprefix_marker_NNN` terms, names `a_note_NNN.txt`) and `c` files at
/// level C under `secret/` (`cee_marker_NNN`, names `c_note_NNN.txt`).
fn fixture(a: usize, c: usize) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("secret")).unwrap();
    for i in 0..a {
        std::fs::write(data.join(format!("a_note_{i:03}.txt")), prose(i, "alpha")).unwrap();
    }
    for i in 0..c {
        std::fs::write(data.join(format!("secret/c_note_{i:03}.txt")), prose(i, "cee")).unwrap();
    }
    std::fs::create_dir_all(&home).unwrap();
    let secret_key = format!("{}/", key_of(&resolve(&data.join("secret"))));
    std::fs::write(home.join("security.json"), serde_json::json!({ secret_key: "C" }).to_string()).unwrap();
    std::fs::write(home.join(".security_version"), "1").unwrap();
    let node = open_node(&home);
    node.registry.add(&data).unwrap();
    let ing = Ingestor::start(node.clone(), governor::Settings::default(), false);
    ing.gov.run_now(None);
    ing.reconcile_all().join().unwrap();
    wait(&ing);
    Fixture { _dir: dir, data, node, ing }
}

fn routing(key: [u8; 32]) -> RoutingConfig {
    RoutingConfig { key_id: "k1".into(), key, profile_version: 3 }
}

fn v3(node: &Arc<Node>, key: Option<[u8; 32]>, bloom: bool) -> Option<NodeProfileV3> {
    let req = ProfileRequest { routing: key.map(routing), bloom };
    match Profile::new(node.clone()).profile(&req).unwrap() {
        Some(ProfileFrame::V3(p)) => Some(p),
        Some(ProfileFrame::V2(_)) => panic!("expected a v3 frame"),
        None => None,
    }
}

fn band<'a>(p: &'a NodeProfileV3, lo: &str, hi: &str) -> &'a ProfileBandV3 {
    p.bands.iter().find(|b| b.lo.to_string() == lo && b.hi.to_string() == hi).unwrap_or_else(|| {
        panic!(
            "no band {lo}..{hi} in {:?}",
            p.bands.iter().map(|b| (b.lo.to_string(), b.hi.to_string())).collect::<Vec<_>>()
        )
    })
}

fn contains(key: &[u8; 32], kind: FilterKind, b: &ProfileBandV3, term: &str) -> bool {
    let f = match kind {
        FilterKind::Terms => b.terms.as_ref(),
        FilterKind::Names => b.names.as_ref(),
    }
    .expect("filter present");
    let bytes = base64url(&f.bits);
    let fk = filter_key(key, kind, &b.lo.to_string(), &b.hi.to_string());
    Bloom::contains_serialized(&bytes, &fk, term).unwrap()
}

fn base64url(s: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).unwrap()
}

fn marker(prefix: &str, i: usize) -> String {
    format!("{prefix}_marker_{i:03}")
}

#[test]
fn level_isolation_bounds_and_keying() {
    let f = fixture(30, 40);
    let p = v3(&f.node, Some(KEY), true).unwrap();
    p.check().unwrap();
    // Bounds are the chunks' actual levels: the A chunks are exactly A..A, the C chunks C..C.
    let a = band(&p, "A", "A");
    let c = band(&p, "C", "C");
    assert!(a.centroids.iter().map(|x| x.n).sum::<i64>() >= 20);
    // A term only in level-C chunks is in no band an A asker can read (bands whose hi <= A).
    let readable: Vec<&ProfileBandV3> =
        p.bands.iter().filter(|b| b.hi <= relay::clearance::Clearance::parse("A").unwrap()).collect();
    assert_eq!(readable.len(), 1);
    let mut leaked = 0;
    for i in 0..40 {
        let t = marker("cee", i);
        assert!(contains(&KEY, FilterKind::Terms, c, &t), "{t} missing from its own band");
        for b in &readable {
            leaked += usize::from(contains(&KEY, FilterKind::Terms, b, &t));
        }
        let names = name_entries(&format!("c_note_{i:03}.txt"));
        assert!(names.iter().all(|n| contains(&KEY, FilterKind::Names, c, n)));
        for b in &readable {
            leaked += usize::from(contains(&KEY, FilterKind::Names, b, &names[0]));
        }
    }
    assert_eq!(leaked, 0, "level-C terms or names appear in a band an A asker reads");
    // And the other way: A terms are in the A band.
    for i in 0..30 {
        assert!(contains(&KEY, FilterKind::Terms, a, &marker("alpha", i)));
    }

    // Keyed hashing: with another routing key, none of the inserted terms match beyond the
    // false-positive rate (30 terms at ~1%).
    let wrong = (0..30).filter(|&i| contains(&OTHER_KEY, FilterKind::Terms, a, &marker("alpha", i))).count();
    assert!(wrong <= 3, "{wrong} of 30 terms matched under another key");
    // A filter key of the same band under the other kind does not match either.
    let swapped = (0..30).filter(|&i| contains(&KEY, FilterKind::Names, a, &marker("alpha", i))).count();
    assert!(swapped <= 3, "{swapped}");

    // Version 2 (no routing key): the same actual bounds, one centroid per band.
    let Some(ProfileFrame::V2(v2)) =
        Profile::new(f.node.clone()).profile(&ProfileRequest { routing: None, bloom: true }).unwrap()
    else {
        panic!("expected v2")
    };
    v2.check().unwrap();
    let bounds: Vec<(String, String)> = v2.bands.iter().map(|b| (b.lo.to_string(), b.hi.to_string())).collect();
    assert_eq!(bounds, vec![("A".to_string(), "A".to_string()), ("C".to_string(), "C".to_string())]);
    assert!(v2.bands.iter().all(|b| b.centroids.len() == 1));
}

#[test]
fn opt_outs() {
    let f = fixture(25, 0);
    let p = v3(&f.node, Some(KEY), false).unwrap();
    assert!(!p.bands.is_empty());
    assert!(p.bands.iter().all(|b| b.terms.is_none() && b.names.is_none() && !b.centroids.is_empty()));
    assert!(!f.node.routing.has_filters(), "filters are not built while the Bloom switch is off");
    // With it on they appear.
    let p = v3(&f.node, Some(KEY), true).unwrap();
    assert!(p.bands.iter().all(|b| b.terms.is_some() && b.names.is_some()));
    // The profile switch lives in the relay, which sends the empty form while it is off; it
    // needs the model to say.
    let (model, dims) = Profile::new(f.node.clone()).profile_model().unwrap();
    assert_eq!(model, f.node.identity.id);
    assert_eq!(dims as usize, f.node.dims);
    // A node with no chunks has nothing to say.
    let empty = tempfile::tempdir().unwrap();
    let node = open_node(&empty.path().join("home"));
    assert!(v3(&node, Some(KEY), true).is_none());
}

#[test]
fn centroids_equal_an_offline_recomputation_from_the_codes() {
    let f = fixture(30, 25);
    let p = v3(&f.node, Some(KEY), true).unwrap();
    let r = f.node.index.reader().unwrap();
    let dims = f.node.dims;
    // Offline: every chunk's stored code, assigned with its band's codebook by the same pure
    // function, summed per (band, cluster).
    let mut books: std::collections::BTreeMap<u8, Vec<(i64, Vec<i8>)>> = Default::default();
    let mut sums: std::collections::BTreeMap<(u8, i64), (i64, Vec<u32>)> = Default::default();
    r.chunk_codes(|_id, bnd, _level, code| {
        let book = books.entry(bnd).or_insert_with(|| r.codebook(bnd).unwrap());
        let cluster = index::assign(code, book);
        let e = sums.entry((bnd, cluster)).or_insert_with(|| (0, vec![0; code.len() * 8]));
        e.0 += 1;
        for (j, o) in e.1.iter_mut().enumerate() {
            *o += u32::from((code[j / 8] >> (j % 8)) & 1);
        }
    })
    .unwrap();
    let levels = r.band_levels().unwrap();
    assert_eq!(levels.len(), 2);
    for bl in levels {
        let offline: Vec<index::BandSums> = sums
            .iter()
            .filter(|((b, _), _)| *b == bl.band)
            .map(|((b, c), (n, ones))| index::BandSums { band: *b, cluster_id: *c, n: *n, ones: ones.clone() })
            .collect();
        assert_eq!(offline.iter().map(|s| s.n).sum::<i64>(), bl.chunks);
        let want: Vec<(String, i64)> = aligner::routing::export_clusters(&offline)
            .iter()
            .map(|s| {
                let mut c = s.centroid();
                c.truncate(dims);
                (encode(&c), s.n)
            })
            .collect();
        let b = p.bands.iter().find(|b| i64::from(b.lo.score()) == bl.min_level).unwrap();
        let got: Vec<(String, i64)> = b.centroids.iter().map(|c| (c.c.clone(), c.n)).collect();
        assert!(!got.is_empty());
        assert_eq!(got, want, "band {}", bl.band);
    }
}

#[test]
fn deletes_leave_the_filters_once_they_are_rebuilt_and_adds_do_not_need_a_rebuild() {
    let f = fixture(30, 40);
    let p = v3(&f.node, Some(KEY), true).unwrap();
    assert!(contains(&KEY, FilterKind::Terms, band(&p, "C", "C"), &marker("cee", 3)));
    let built = f.node.routing.with_filters(&f.node.index, "k1", &KEY, |fl, _| fl.built_at).unwrap();

    // A new file is added to the cache as it is indexed: no rebuild.
    std::fs::write(f.data.join("a_note_new.txt"), "brandnew_marker_900 logged.\n").unwrap();
    f.ing.reconcile_all().join().unwrap();
    wait(&f.ing);
    let p = v3(&f.node, Some(KEY), true).unwrap();
    assert!(contains(&KEY, FilterKind::Terms, band(&p, "A", "A"), "brandnew_marker_900"));
    assert!(contains(&KEY, FilterKind::Names, band(&p, "A", "A"), "a_note_new.txt"));
    let after = f.node.routing.with_filters(&f.node.index, "k1", &KEY, |fl, _| fl.built_at).unwrap();
    assert_eq!(built, after, "an add must not rebuild");

    // Delete 34 of the 40 level-C files: enough chunks removed for the governor to rebuild.
    for i in 0..34 {
        std::fs::remove_file(f.data.join(format!("secret/c_note_{i:03}.txt"))).unwrap();
    }
    f.ing.reconcile_all().join().unwrap();
    wait(&f.ing);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (_, removed) = f.node.index.reader().unwrap().filter_counters().unwrap();
        if removed == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the governor did not rebuild the filters (removed = {removed})");
        std::thread::sleep(Duration::from_millis(100));
    }
    wait(&f.ing);
    let p = v3(&f.node, Some(KEY), true).unwrap();
    let c = band(&p, "C", "C");
    let gone = (0..34).filter(|&i| contains(&KEY, FilterKind::Terms, c, &marker("cee", i))).count();
    assert!(gone <= 1, "{gone} deleted terms are still in the filter");
    for i in 34..40 {
        assert!(contains(&KEY, FilterKind::Terms, c, &marker("cee", i)));
    }
    let gone_names = (0..34).filter(|&i| contains(&KEY, FilterKind::Names, c, &format!("c_note_{i:03}.txt"))).count();
    assert!(gone_names <= 1, "{gone_names} deleted names are still in the filter");
}

#[test]
fn a_band_over_capacity_drops_terms_and_the_frame_still_checks() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".security_version"), "1").unwrap();
    let cap = aligner::routing::capacity_for_bits(aligner::routing::MAX_TERM_FILTER_BITS);
    let per_file = 3000;
    let files = (cap + 4000) / per_file + 1;
    for f in 0..files {
        let body: String = (0..per_file).map(|j| format!("tok_{:06} ", f * per_file + j)).collect();
        std::fs::write(data.join(format!("big_{f:02}.txt")), body).unwrap();
    }
    let node = open_node(&home);
    node.registry.add(&data).unwrap();
    let ing = Ingestor::start(node.clone(), governor::Settings::default(), false);
    ing.gov.run_now(None);
    ing.reconcile_all().join().unwrap();
    wait(&ing);

    let p = v3(&node, Some(KEY), true).unwrap();
    p.check().unwrap();
    let b = band(&p, "A", "A");
    let t = b.terms.as_ref().unwrap();
    assert!(t.m <= i64::from(aligner::routing::MAX_TERM_FILTER_BITS), "m = {}", t.m);
    let (dropped, inserted) = node
        .routing
        .with_filters(&node.index, "k1", &KEY, |fl, _| {
            fl.bands
                .values()
                .filter_map(|b| b.terms.as_ref())
                .map(|t| (t.dropped, t.inserted))
                .fold((0, 0), |a, x| (a.0 + x.0, a.1 + x.1))
        })
        .unwrap();
    assert!(dropped > 0, "no terms dropped over {cap}");
    assert!(inserted <= cap);
    assert!(serde_json::to_string(&p).unwrap().len() < 1 << 20);
}

fn http(addr: &str, method: &str, path: &str, token: Option<&str>, body: &str) -> (u16, String) {
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    let auth = token.map(|t| format!("X-Admin-Token: {t}\r\n")).unwrap_or_default();
    write!(s, "{method} {path} HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status = out.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, out.split("\r\n\r\n").nth(1).unwrap_or("").to_string())
}

#[test]
fn the_egress_route_reads_and_changes_the_owner_switches_and_persists_them() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let node = open_node(&home);
    let ing = Ingestor::start(node.clone(), governor::Settings::default(), false);
    let app = aligner::api::App::new(
        node.clone(),
        ing,
        "tok".into(),
        None,
        None,
        aligner::api::AtRest { key_store: "file", from_agent: false },
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    rt.spawn(async move { axum::serve(listener, aligner::api::router(app)).await.unwrap() });

    assert_eq!(http(&addr, "GET", "/egress", None, "").0, 401);
    assert_eq!(http(&addr, "PUT", "/egress", Some("wrong"), "{}").0, 401);
    let (s, b) = http(&addr, "GET", "/egress", Some("tok"), "");
    assert_eq!(s, 200);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&b).unwrap(),
        serde_json::json!({"stats": true, "profile": true, "bloom": true, "log_watch": false})
    );
    let (s, b) = http(&addr, "PUT", "/egress", Some("tok"), r#"{"bloom": false, "stats": false}"#);
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&b).unwrap(),
        serde_json::json!({"stats": false, "profile": true, "bloom": false, "log_watch": false})
    );
    let live = node.egress.get();
    assert!(!live.stats && live.profile && !live.bloom, "applied at once");
    assert_eq!(http(&addr, "PUT", "/egress", Some("tok"), r#"{"nonsense": 1}"#).0, 422);
    // Saved: a node opened on the same home starts with the same switches.
    drop(rt);
    let saved = std::fs::read_to_string(home.join("egress.json")).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&saved).unwrap(),
        serde_json::json!({"stats": false, "profile": true, "bloom": false, "log_watch": false})
    );
    assert_eq!(
        aligner::egress::load(&Home::at(&home)),
        aligner::egress::Settings { stats: false, profile: true, bloom: false, log_watch: false }
    );
}

#[test]
fn a_file_moved_up_a_level_leaves_the_lower_band_at_the_next_profile() {
    let f = fixture(30, 25);
    let p = v3(&f.node, Some(KEY), true).unwrap();
    assert!(contains(&KEY, FilterKind::Terms, band(&p, "A", "A"), &marker("alpha", 5)));
    // Moving a file under secret/ raises it to C: one chunk removed, far below the governor's
    // rebuild fraction. The next profile must not carry its terms in the A band anyway.
    std::fs::rename(f.data.join("a_note_005.txt"), f.data.join("secret/a_note_005.txt")).unwrap();
    f.ing.reconcile_all().join().unwrap();
    wait(&f.ing);
    let p = v3(&f.node, Some(KEY), true).unwrap();
    assert!(!contains(&KEY, FilterKind::Terms, band(&p, "A", "A"), &marker("alpha", 5)));
    assert!(!contains(&KEY, FilterKind::Names, band(&p, "A", "A"), "a_note_005.txt"));
    assert!(contains(&KEY, FilterKind::Terms, band(&p, "C", "C"), &marker("alpha", 5)));
}
