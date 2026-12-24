//! The command line: `serve`, `index`, `search`, `status`, `convert-worker`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use relay::clearance::Clearance;
use relay::frames::{QueryType, RetrieveRequest, Vertical};
use relay::retrieval::{CancelToken, RetrievalContext, RetrievalHandler};
use serde_json::{json, Value};

use crate::handler::Handler;
use crate::ingestor::Ingestor;
use crate::node::{Config, Node};
use crate::paths::{self, Home};
use crate::serve::{self, ServeOptions};

const USAGE: &str = "\
aligner: the TiDani node

USAGE:
  aligner serve [--sources-file FILE] [--host 127.0.0.1] [--port 8000] [--home DIR] [--model-dir DIR]
  aligner index [PATH...] [--home DIR] [--model-dir DIR] [--in-process]
  aligner search --explain --batch FILE [--k 10]   (diagnosis, one JSON line per question)
  aligner search QUERY [--explain] [--level A] [--k 5] [--type search|keyword] [--verticals text,code,tabular] [--home DIR] [--model-dir DIR]
  aligner status [--home DIR]
  aligner access-log [--home DIR] [--tail N]   (decrypts the access log: one JSON line per retrieval)
  aligner convert-worker          (internal: one isolated conversion, request on stdin)
  aligner secrets-protocol        (internal: prints the agent handoff protocol this node speaks)

`serve --secrets-stdin` reads the storage key and device key from one line on stdin (how the
agent starts it). Otherwise the storage key comes from the OS keystore, made on first use, or,
with TIDANI_HEADLESS=1, from ~/.swarm/agent/secrets (README, \"At rest\").

The home is ~/.swarm/aligner (or SWARM_ALIGNER_HOME). The model directory is --model-dir,
else SWARM_MODEL_DIR, else ./model beside the binary, else ~/.swarm/aligner/models/embed.
`index`, `search` and `status` open the index themselves: stop `serve` first (one process
per index); `status` asks a running node instead when there is one.
";

/// Parsed flags: `--name value` pairs and positional words.
#[derive(Debug, Default)]
pub struct Args {
    /// Positional arguments.
    pub words: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

const SWITCHES: &[&str] = &["--in-process", "--json", "--help", "--explain", "--secrets-stdin"];

impl Args {
    /// Parses `args` (without the command).
    pub fn parse(args: &[String]) -> Result<Args, String> {
        let mut out = Args::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if let Some(name) = a.strip_prefix("--") {
                if let Some((k, v)) = name.split_once('=') {
                    out.flags.push((format!("--{k}"), Some(v.to_string())));
                } else if SWITCHES.contains(&a.as_str()) {
                    out.flags.push((a.clone(), None));
                } else {
                    let v = it.next().ok_or_else(|| format!("{a} needs a value"))?;
                    out.flags.push((a.clone(), Some(v.clone())));
                }
            } else {
                out.words.push(a.clone());
            }
        }
        Ok(out)
    }

    /// A flag's value.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.flags.iter().rev().find(|(k, _)| k == name).and_then(|(_, v)| v.as_deref())
    }

    /// Whether a switch is present.
    pub fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|(k, _)| k == name)
    }
}

/// Runs the command line; returns the exit code.
pub fn main(argv: Vec<String>) -> i32 {
    let Some(cmd) = argv.first().cloned() else {
        eprint!("{USAGE}");
        return 2;
    };
    let args = match Args::parse(&argv[1..]) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("aligner: {e}\n\n{USAGE}");
            return 2;
        }
    };
    if args.has("--help") || cmd == "--help" || cmd == "help" {
        print!("{USAGE}");
        return 0;
    }
    let home = Home::locate(args.get("--home").map(Path::new));
    match cmd.as_str() {
        "serve" => {
            let port = match args.get("--port").unwrap_or("8000").parse::<u16>() {
                Ok(p) => p,
                Err(_) => {
                    eprintln!("aligner: --port must be a port number");
                    return 2;
                }
            };
            serve::run(ServeOptions {
                home,
                sources_file: args.get("--sources-file").map(PathBuf::from),
                host: args.get("--host").unwrap_or("127.0.0.1").to_string(),
                port,
                model_dir: args.get("--model-dir").map(PathBuf::from),
                worker: None,
                secrets_stdin: args.has("--secrets-stdin"),
            })
        }
        // The agent asks this before it starts a node, to know the secrets go on stdin.
        "secrets-protocol" => {
            println!("{}", secrets::handoff::PROTOCOL);
            0
        }
        "index" => index(home, &args),
        "search" => search(home, &args),
        "status" => status(home),
        "access-log" => access_log(home, &args),
        other => {
            eprintln!("aligner: unknown command {other:?}\n\n{USAGE}");
            2
        }
    }
}

fn open(home: Home, args: &Args, query_threads: usize) -> Result<Arc<Node>, String> {
    let model_dir = paths::model_dir(args.get("--model-dir").map(Path::new), &home)?;
    let worker = if args.has("--in-process") { None } else { serve::self_worker() };
    let key = crate::keys::obtain(false)?;
    Node::open(Config {
        home,
        model_dir,
        worker,
        query_threads,
        tabular: true,
        sources_file: None,
        key: Some(key.storage),
    })
    .map(Arc::new)
    .map_err(|e| e.to_string())
}

/// A node runs on this home: its port, from `serve.json`, if it answers.
fn running_port(home: &Home) -> Option<u16> {
    let text = std::fs::read_to_string(home.base.join("serve.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let port = u16::try_from(v.get("port")?.as_u64()?).ok()?;
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(300),
    )
    .ok()?;
    Some(port)
}

fn index(home: Home, args: &Args) -> i32 {
    if running_port(&home).is_some() {
        eprintln!("aligner: a node is running on this home; ask it instead (POST /sources/ingest), or stop it");
        return 1;
    }
    let node = match open(home, args, 1) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("aligner: {e}");
            return 1;
        }
    };
    for p in &args.words {
        match node.registry.add(Path::new(p)) {
            Ok(s) => eprintln!("aligner: added {}", s.path),
            Err(crate::sources::AddError::Conflict { reason: "duplicate", .. }) => {}
            Err(e) => {
                eprintln!("aligner: {p}: {e:?}");
                return 1;
            }
        }
    }
    let ingest = Ingestor::start(node.clone(), governor::Settings::default(), true);
    let started = std::time::Instant::now();
    let _ = ingest.reconcile_all().join();
    ingest.wait_idle(Duration::from_secs(24 * 3600));
    ingest.gov.shutdown();
    let counts = node.index.reader().and_then(|r| r.ledger_counts()).unwrap_or_default();
    println!(
        "{}",
        json!({
            "indexed": counts.indexed, "skipped": counts.skipped, "failed": counts.failed, "stale": counts.stale,
            "chunks": crate::api::chunk_count(&node), "seconds": started.elapsed().as_secs_f64(),
        })
    );
    drop(ingest);
    node.release_ingest_embedder();
    serve::close(node);
    0
}

/// A search through the relay's handler at `level`, as JSON (the CLI and `GET /search`).
pub fn local_search(
    node: &Arc<Node>,
    query: &str,
    level: Clearance,
    k: usize,
    query_type: Option<&str>,
    verticals: Option<&str>,
    relative: bool,
) -> Result<Value, String> {
    local_search_budget(node, query, level, k, query_type, verticals, relative, None)
}

/// [`local_search`] with an explicit time budget in milliseconds (`None`: the handler's default,
/// 4000). The retriever drops a lane still running at 60% of the budget, so a measurement of a
/// cold first query passes a budget large enough that no lane is dropped: otherwise every cold
/// query that outlasts the lane deadline reports the same time (2400 ms plus overhead at 4000).
#[allow(clippy::too_many_arguments)]
pub fn local_search_budget(
    node: &Arc<Node>,
    query: &str,
    level: Clearance,
    k: usize,
    query_type: Option<&str>,
    verticals: Option<&str>,
    relative: bool,
    budget_ms: Option<u64>,
) -> Result<Value, String> {
    let verticals: Vec<Vertical> = match verticals {
        None => vec![Vertical::Text, Vertical::Code],
        Some(v) => v
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| match s {
                "text" => Ok(Vertical::Text),
                "code" => Ok(Vertical::Code),
                "tabular" => Ok(Vertical::Tabular),
                other => Err(format!("unknown vertical {other:?}")),
            })
            .collect::<Result<_, _>>()?,
    };
    let query_type = match query_type.unwrap_or("search") {
        "search" => QueryType::Search,
        "keyword" => QueryType::Keyword,
        "broad" => QueryType::Broad,
        other => return Err(format!("unknown query type {other:?}")),
    };
    let request: RetrieveRequest = serde_json::from_value(json!({
        "query": query, "top_k": k.clamp(1, 50), "verticals": verticals, "query_type": query_type,
    }))
    .map_err(|e| e.to_string())?;
    let ctx = RetrievalContext {
        request_id: "local".into(),
        level,
        grant_id: "local".into(),
        session_id: "local".into(),
        cancel: CancelToken::default(),
    };
    let mut handler = Handler::new(node.clone(), None);
    if let Some(b) = budget_ms.filter(|b| *b > 0) {
        handler.budget_ms = b;
    }
    // `relative`: name results exactly as the relay sends them (`GET /search`); the CLI keeps the
    // owner's absolute paths.
    let handler = if relative { handler.with_relative_sources() } else { handler };
    let out = handler.retrieve(&request, &ctx).map_err(|e| e.0)?;
    Ok(json!({ "level": level.level(), "results": out.results, "source_names": out.source_names }))
}

/// One question's diagnosis: the retriever's confidence and floor, every fused candidate with
/// its file, offsets, probability and signals (no reads), and the hits `retrieve` returns with
/// their passages. For measurement on a local index; never sent anywhere.
fn explain_one(node: &Arc<Node>, query: &str, level: i64, k: usize, keyword: bool) -> Value {
    let reader = node.index.reader().ok();
    let qt = if keyword { retrieve::QueryType::Keyword } else { retrieve::QueryType::Auto };
    let ranked = node.retriever.rank(query, level, qt, std::time::Instant::now() + Duration::from_secs(4), true);
    let cands: Vec<Value> = ranked
        .candidates
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let loc = reader.as_ref().and_then(|r| r.chunk_location(s.candidate.chunk_id, level).ok().flatten());
            json!({
                "rank": i + 1, "chunk_id": s.candidate.chunk_id,
                "file": loc.as_ref().map(|l| l.rel_path.clone()),
                "start": loc.as_ref().map(|l| l.start), "end": loc.as_ref().map(|l| l.end),
                "p": s.p, "strong": s.strong, "features": s.features,
                "keyword": s.candidate.keyword, "dense": s.candidate.dense, "exact": s.candidate.exact,
            })
        })
        .collect();
    let mut req = retrieve::Request::new(query, level);
    req.k = k.clamp(1, retrieve::MAX_K);
    req.query_type = qt;
    req.budget_ms = 4_000;
    let (status, hits) = match node.retriever.retrieve(&req) {
        Ok(r) => {
            let st: Vec<Value> =
                r.lists.iter().map(|l| json!({ "vertical": l.vertical, "status": l.status })).collect();
            let hits: Vec<Value> = r
                .hits()
                .map(|h| json!({ "chunk_id": h.chunk_id, "file": h.file, "score": h.score, "text": h.passages.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join("\n") }))
                .collect();
            (Value::Array(st), Value::Array(hits))
        }
        Err(e) => (json!(e.to_string()), Value::Null),
    };
    json!({
        "confidence": ranked.confidence, "floor": ranked.floor, "floor_model": ranked.floor_model,
        "state": ranked.state, "topic": ranked.topic, "topic_score": ranked.topic_score, "topic_floor": ranked.topic_floor,
        "lanes": ranked.lanes, "lists": status, "candidates": cands, "hits": hits,
    })
}

/// `search --explain --batch FILE`: one JSON object per line in (`id`, `question`, `level`,
/// optional `keyword: true`), one diagnosis per line out.
fn explain_batch(node: &Arc<Node>, file: &str, k: usize) -> i32 {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("aligner: {file}: {e}");
            return 1;
        }
    };
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(q) = serde_json::from_str::<Value>(line) else {
            eprintln!("aligner: bad line in {file}");
            return 1;
        };
        let question = q.get("question").and_then(Value::as_str).unwrap_or_default();
        let level = Clearance::parse(q.get("level").and_then(Value::as_str).unwrap_or("A")).unwrap_or(Clearance::MIN);
        let keyword = q.get("keyword").and_then(Value::as_bool).unwrap_or(false);
        let mut out = explain_one(node, question, crate::levels::to_index(level), k, keyword);
        out["id"] = q.get("id").cloned().unwrap_or(Value::Null);
        println!("{out}");
    }
    0
}

fn search(home: Home, args: &Args) -> i32 {
    if let (true, Some(batch)) = (args.has("--explain"), args.get("--batch")) {
        let k = args.get("--k").and_then(|k| k.parse().ok()).unwrap_or(10);
        if running_port(&home).is_some() {
            eprintln!("aligner: a node is running on this home; stop it first");
            return 1;
        }
        let node = match open(home, args, 1) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("aligner: {e}");
                return 1;
            }
        };
        let code = explain_batch(&node, batch, k);
        serve::close(node);
        return code;
    }
    let Some(query) = args.words.first() else {
        eprintln!("aligner: search needs a query\n\n{USAGE}");
        return 2;
    };
    let level = match Clearance::parse(args.get("--level").unwrap_or("A")) {
        Ok(l) => l,
        Err(_) => {
            eprintln!("aligner: --level is not a clearance level");
            return 2;
        }
    };
    let k = args.get("--k").and_then(|k| k.parse().ok()).unwrap_or(5);
    if running_port(&home).is_some() {
        eprintln!("aligner: a node is running on this home; use its GET /search, or stop it");
        return 1;
    }
    let node = match open(home, args, 1) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("aligner: {e}");
            return 1;
        }
    };
    if args.has("--explain") {
        // The retriever's own view: confidence, floor and which weights produced them.
        let mut req = retrieve::Request::new(query.as_str(), crate::levels::to_index(level));
        req.k = k.clamp(1, retrieve::MAX_K);
        if args.get("--type") == Some("keyword") {
            req.query_type = retrieve::QueryType::Keyword;
        }
        req.budget_ms = 4_000;
        let code = match node.retriever.retrieve(&req) {
            Ok(r) => {
                let lists: Vec<Value> = r
                    .lists
                    .iter()
                    .map(|l| json!({ "vertical": l.vertical, "status": l.status, "results": l.results.len() }))
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "confidence": r.confidence, "floor": r.floor, "floor_model": r.floor_model,
                        "state": r.state, "lanes": r.lanes, "lists": lists,
                    }))
                    .unwrap_or_default()
                );
                0
            }
            Err(e) => {
                eprintln!("aligner: {e}");
                1
            }
        };
        serve::close(node);
        return code;
    }
    let code = match local_search(&node, query, level, k, args.get("--type"), args.get("--verticals"), false) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            0
        }
        Err(e) => {
            eprintln!("aligner: {e}");
            1
        }
    };
    serve::close(node);
    code
}

/// `access-log`: the records of `access.log`, decrypted with the node's storage key, one JSON
/// line each; a line that does not authenticate prints `{"error": ...}` and the rest still read.
fn access_log(home: Home, args: &Args) -> i32 {
    let tail = match args.get("--tail").map(str::parse::<usize>) {
        None => usize::MAX,
        Some(Ok(n)) => n,
        Some(Err(_)) => {
            eprintln!("aligner: --tail must be a number");
            return 2;
        }
    };
    let keys = match crate::keys::obtain(false) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("aligner: storage key: {e}");
            return 1;
        }
    };
    let records = crate::access::read(&home.access_log(), &keys.storage);
    let skip = records.len().saturating_sub(tail);
    for r in records.into_iter().skip(skip) {
        match r {
            Ok(v) => println!("{v}"),
            Err(e) => println!("{}", json!({ "error": e })),
        }
    }
    0
}

fn status(home: Home) -> i32 {
    if let Some(port) = running_port(&home) {
        // Ask the running node: /health needs no token.
        use std::io::{Read, Write};
        let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) else { return 1 };
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = write!(s, "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        let mut body = String::new();
        let _ = s.read_to_string(&mut body);
        match body.split_once("\r\n\r\n") {
            Some((_, b)) => println!("{b}"),
            None => println!("{body}"),
        }
        return 0;
    }
    // Not running: read the stores without loading the model.
    let sources = crate::sources::Registry::open(home.sources_file()).map(|r| r.list()).unwrap_or_default();
    let db = home.index_db();
    let size: u64 = std::fs::read_dir(home.index_dir())
        .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum())
        .unwrap_or(0);
    // The ledger counts, read-only straight from the database (no model needed).
    // The index is encrypted: without the key there is no ledger to read.
    let key = crate::keys::obtain(false).ok().map(|s| s.storage.derive(secrets::purpose::INDEX_DB));
    let ledger = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|c| {
            if let Some(k) = &key {
                c.execute_batch(&k.sqlcipher_pragma())?;
            }
            let mut s = c.prepare("SELECT status, count(*) FROM files GROUP BY status")?;
            let rows = s.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
            let mut m = serde_json::Map::new();
            for r in rows {
                let (st, n) = r?;
                let name = match st {
                    1 => "indexed",
                    2 => "skipped",
                    3 => "failed",
                    _ => "stale",
                };
                m.insert(name.into(), json!(n));
            }
            Ok(Value::Object(m))
        })
        .unwrap_or(Value::Null);
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "running": false,
            "home": home.base,
            "index": db,
            "index_bytes": size,
            "ledger": ledger,
            "sources": sources,
        }))
        .unwrap_or_default()
    );
    0
}
