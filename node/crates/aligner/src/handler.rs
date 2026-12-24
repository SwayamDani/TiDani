//! Retrieval for the relay ([`relay::retrieval::RetrievalHandler`]): text and code through the
//! retrieve crate, tabular through the tabular store.
//!
//! The tabular vertical in `search` mode returns schema cards for the tables of the files among
//! the text and code hits returned in the same response (RFC §10: cards only for tables the
//! results touch; with tabular alone, the top k of one search); the frame
//! has no field for model-written SQL in `search` mode, so no rows are returned there. `sql`
//! mode (the frame's `sql` field) runs validated SQL; `schema` mode returns the cards as one
//! chunk.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use relay::clearance::Clearance;
use relay::frames::{MatchState, Mode, QueryType, RetrieveRequest, RetrievedChunk, Vertical};
use relay::retrieval::{RetrievalContext, RetrievalFailure, RetrievalHandler, RetrievalOutput};
use serde_json::{json, Map, Value};

use crate::levels::{from_index, to_index};
use crate::mentions::{self, Pin};
use crate::node::Node;

/// Called with the files a search found stale, to queue them for re-examination.
pub type StaleHook = Arc<dyn Fn(Vec<index::FileId>) + Send + Sync>;

/// Called with the tabular files (index source id, relative path) a query found changed.
pub type TabularStaleHook = Arc<dyn Fn(Vec<(i64, String)>) + Send + Sync>;

/// Called with the files whose chunks a search returned as relevant (feeds the hot tier).
pub type QueriedHook = Arc<dyn Fn(Vec<index::FileId>) + Send + Sync>;

/// The node's retrieval handler.
pub struct Handler {
    node: Arc<Node>,
    stale: Option<StaleHook>,
    tabular_stale: Option<TabularStaleHook>,
    queried: Option<QueriedHook>,
    /// `Some(home)`: results name their file relative to its source root (`paths::wire_source`),
    /// as they must when they leave the node. `None`: the absolute key (local search only).
    relative: Option<Option<PathBuf>>,
    /// Time budget of one search, in milliseconds.
    pub budget_ms: u64,
}

impl std::fmt::Debug for Handler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handler").finish()
    }
}

fn vertical_of(v: retrieve::Vertical) -> Vertical {
    match v {
        retrieve::Vertical::Text => Vertical::Text,
        retrieve::Vertical::Code => Vertical::Code,
        retrieve::Vertical::Tabular => Vertical::Tabular,
    }
}

fn unit_kind_name(k: u8) -> &'static str {
    match k {
        1 => "page",
        2 => "slide",
        3 => "sheet",
        4 => "symbol",
        5 => "section",
        _ => "none",
    }
}

/// Rows as the wire carries them, for the result's metadata.
fn cell(v: &tabular::sql::CellValue) -> Value {
    use tabular::sql::CellValue::*;
    match v {
        Null => Value::Null,
        Bool(b) => json!(b),
        Int(i) => json!(i),
        Float(f) => json!(f),
        Text(s) => json!(s),
    }
}

fn cell_text(v: &tabular::sql::CellValue) -> String {
    use tabular::sql::CellValue::*;
    match v {
        Null => String::new(),
        Bool(b) => b.to_string(),
        Int(i) => i.to_string(),
        Float(f) => f.to_string(),
        Text(s) => s.clone(),
    }
}

/// The contract's bounds on tabular metadata (`swarm_contracts.tabular`).
const MAX_TABLE_WARNINGS: usize = 8;
const MAX_WARNING_CHARS: usize = 240;
const MAX_ERROR_CHARS: usize = 2_000;
const MAX_NAME_CHARS: usize = 512;
/// The most rows one SQL result carries, whatever `top_k` asks.
pub const MAX_RESULT_ROWS: usize = 200;

/// `s` cut to at most `max` characters, on a character boundary.
fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// Warnings as the contract bounds them: at most 8, each non-empty and at most 240 characters.
fn bounded_warnings(w: &[String]) -> Value {
    json!(w
        .iter()
        .filter(|x| !x.is_empty())
        .take(MAX_TABLE_WARNINGS)
        .map(|x| cut(x, MAX_WARNING_CHARS))
        .collect::<Vec<_>>())
}

/// Row cap of a SQL request: `top_k` clamped to `1..=200` (a zero or negative `top_k` means 1).
pub fn sql_max_rows(top_k: i64) -> usize {
    usize::try_from(top_k.max(1)).unwrap_or(MAX_RESULT_ROWS).min(MAX_RESULT_ROWS)
}

/// Metadata of a `schema_card` chunk. `matched` is the floor's verdict on the search hit that
/// named the table (`match` or `weak`, [`match_flag`]).
pub fn card_metadata(path: &str, card: &tabular::card::SchemaCard, matched: &str) -> Map<String, Value> {
    let mut metadata = Map::new();
    metadata.insert("kind".into(), json!("schema_card"));
    metadata.insert("path".into(), json!(cut(path, MAX_NAME_CHARS)));
    metadata.insert("table".into(), json!(card.table));
    metadata.insert("sheet".into(), json!(cut(&card.sheet, MAX_NAME_CHARS)));
    metadata.insert("warnings".into(), bounded_warnings(&card.warnings));
    metadata.insert("match".into(), json!(matched));
    metadata
}

/// Metadata of a `sql_result` chunk.
pub fn sql_result_metadata(result: &tabular::sql::QueryResult) -> Map<String, Value> {
    use tabular::sql::Truncation;
    let mut metadata = Map::new();
    metadata.insert("kind".into(), json!("sql_result"));
    metadata.insert("columns".into(), json!(result.columns.iter().map(|c| cut(c, MAX_NAME_CHARS)).collect::<Vec<_>>()));
    metadata.insert(
        "rows".into(),
        Value::Array(result.rows.iter().map(|r| Value::Array(r.iter().map(cell).collect())).collect()),
    );
    metadata.insert("total_rows".into(), json!(result.total_rows));
    metadata.insert(
        "truncated".into(),
        match result.truncated {
            Some(Truncation::Rows) => json!("rows"),
            Some(Truncation::Bytes) => json!("bytes"),
            None => Value::Null,
        },
    );
    metadata.insert("sql_executed".into(), json!(result.sql_executed));
    let tables: Vec<Value> = result
        .tables
        .iter()
        .map(|t| json!({ "table": t.table, "rel_path": cut(&t.rel_path, MAX_NAME_CHARS), "sheet": cut(&t.sheet, MAX_NAME_CHARS), "warnings": bounded_warnings(&t.warnings) }))
        .collect();
    metadata.insert("tables".into(), Value::Array(tables));
    metadata
}

/// The message and `error_kind` of a refused or failed statement. A re-read file that changed
/// since it was indexed is `stale`: nothing ran, the file is queued for re-indexing, and the
/// statement was not wrong.
pub fn sql_error_metadata(e: &tabular::sql::QueryError) -> Map<String, Value> {
    use tabular::sql::QueryError;
    let kind = match e {
        QueryError::Rejected(_) => "rejected",
        QueryError::Timeout(_) => "timeout",
        QueryError::Failed(_) => "failed",
        QueryError::Stale(_) => "stale",
    };
    let mut metadata = Map::new();
    metadata.insert("kind".into(), json!("sql_error"));
    metadata.insert("error".into(), json!(cut(&e.to_string(), MAX_ERROR_CHARS)));
    metadata.insert("error_kind".into(), json!(kind));
    metadata
}

/// The floor's verdict on one result, carried in `metadata.match` (text, code and schema
/// cards): `match`, or `weak` (returned for the reranker to judge). The response-level verdict
/// is `retrieve_response.match_state` ([`state_of`]).
fn match_flag(hit: &retrieve::Hit) -> &'static str {
    if hit.above_floor {
        "match"
    } else {
        "weak"
    }
}

/// The retriever's three states as the frame carries them; `None` (unknown) when a list could
/// not be completed, since no lane answering in time is not a refusal.
fn state_of(resp: &retrieve::Response) -> Option<MatchState> {
    if resp.lists.iter().any(|l| l.status == retrieve::Status::Incomplete) {
        return None;
    }
    Some(match resp.state {
        retrieve::MatchState::Match => MatchState::Match,
        retrieve::MatchState::Weak => MatchState::Weak,
        retrieve::MatchState::NoMatch => MatchState::NoMatch,
    })
}

impl Handler {
    /// A handler over `node`.
    pub fn new(node: Arc<Node>, stale: Option<StaleHook>) -> Handler {
        Handler { node, stale, tabular_stale: None, queried: None, relative: None, budget_ms: 4_000 }
    }

    /// Name results relative to their source root (RFC 0002 §10): the relay's handler, whose
    /// results leave the node.
    pub fn with_relative_sources(mut self) -> Handler {
        self.relative = Some(crate::paths::user_home());
        self
    }

    /// A result's `source`: relative for the relay, the absolute key for local search.
    fn source_of(&self, root: &str, rel_path: &str) -> String {
        match &self.relative {
            Some(home) => crate::paths::wire_source(Path::new(root), rel_path, home.as_deref()),
            None => crate::paths::key_of(&Path::new(root).join(rel_path)),
        }
    }

    /// Tell `hook` which files a search returned (the hot tier promotes them).
    pub fn with_queried(mut self, hook: QueriedHook) -> Handler {
        self.queried = Some(hook);
        self
    }

    /// Also queue the spreadsheets a SQL query found changed.
    pub fn with_tabular_stale(mut self, hook: TabularStaleHook) -> Handler {
        self.tabular_stale = Some(hook);
        self
    }

    fn search(
        &self,
        query: &str,
        qt: QueryType,
        k: usize,
        level: Clearance,
        verticals: Vec<retrieve::Vertical>,
        pin: &Option<Pin>,
    ) -> Result<retrieve::Response, RetrievalFailure> {
        let mut req = retrieve::Request::new(query, to_index(level));
        req.verticals = verticals;
        req.k = mentions::search_k(pin, k).clamp(1, retrieve::MAX_K);
        req.query_type = match qt {
            QueryType::Keyword => retrieve::QueryType::Keyword,
            // `broad` (diversified) and `aggregate` are not separate modes in the retrieve
            // crate yet: they run as an ordinary search.
            QueryType::Search | QueryType::Broad | QueryType::Aggregate => retrieve::QueryType::Auto,
        };
        req.budget_ms = self.budget_ms;
        let mut resp = self.node.retriever.retrieve(&req).map_err(|e| {
            // The error text can quote the question: local only.
            crate::nodelog::event(crate::nodelog::Level::Warn, "search failed", &[crate::nodelog::local("error", &e)]);
            RetrievalFailure(e.to_string())
        })?;
        if std::env::var_os("TIDANI_SEARCH_TIMINGS").is_some() {
            // Profiling aid: where one search's time went (durations and counts only, never text).
            let t = &resp.timings;
            crate::nodelog::event(
                crate::nodelog::Level::Info,
                "search timings",
                &[
                    crate::nodelog::local("total_ms", resp.elapsed_ms),
                    crate::nodelog::local("rank_ms", format!("{:.1}", t.rank_ms)),
                    crate::nodelog::local("query_embed_ms", format!("{:.1}", t.query_embed_ms)),
                    crate::nodelog::local("read_ms", format!("{:.1}", t.read_ms)),
                    crate::nodelog::local("dense_select_ms", format!("{:.1}", t.dense_select_ms)),
                    crate::nodelog::local("dense_selects", t.dense_selects),
                    crate::nodelog::local("passages_embedded", t.passages_embedded),
                    crate::nodelog::local("keyword_select_ms", format!("{:.1}", t.keyword_select_ms)),
                    crate::nodelog::local("results", resp.hits().count()),
                ],
            );
        }
        mentions::restrict(pin, &mut resp, &self.node, to_index(level), k);
        if !resp.dropped.stale_files.is_empty() {
            if let Some(h) = &self.stale {
                h(resp.dropped.stale_files.clone());
            }
        }
        if let Some(h) = &self.queried {
            let files = self.hit_files(&resp);
            if !files.is_empty() {
                h(files);
            }
        }
        Ok(resp)
    }

    /// The files behind the relevant hits of a response.
    fn hit_files(&self, resp: &retrieve::Response) -> Vec<index::FileId> {
        let Ok(reader) = self.node.index.reader() else { return Vec::new() };
        let mut out: Vec<index::FileId> = resp
            .hits()
            .filter(|h| h.above_floor)
            .filter_map(|h| reader.chunk_location(h.chunk_id, i64::MAX).ok().flatten().map(|l| l.file_id))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Text and code results as wire chunks.
    fn chunks(&self, resp: &retrieve::Response, max_level: i64) -> Vec<RetrievedChunk> {
        let Ok(reader) = self.node.index.reader() else { return Vec::new() };
        let mut out = Vec::new();
        for list in &resp.lists {
            for hit in &list.results {
                let Ok(Some(loc)) = reader.chunk_location(hit.chunk_id, max_level) else { continue };
                let text: Vec<&str> = hit.passages.iter().map(|p| p.text.as_str()).collect();
                let mut metadata = Map::new();
                metadata.insert("path".into(), json!(hit.file));
                metadata.insert("unit_kind".into(), json!(unit_kind_name(hit.unit_kind)));
                if let Some(u) = &hit.unit_ref {
                    metadata.insert("unit".into(), json!(u));
                }
                metadata.insert("provenance".into(), serde_json::to_value(hit.provenance).unwrap_or(Value::Null));
                metadata.insert("match".into(), json!(match_flag(hit)));
                out.push(RetrievedChunk {
                    text: text.join("\n"),
                    score: f64::from(hit.score),
                    source: self.source_of(&loc.source_root, &loc.rel_path),
                    chunk_id: hit.chunk_id.to_string(),
                    level: from_index(hit.level),
                    vertical: vertical_of(list.vertical),
                    metadata,
                });
            }
        }
        out
    }

    /// Schema cards for the tables of the files `chunks` (the text and code results being
    /// returned) come from, best first, at most `k`.
    fn cards_for(&self, chunks: &[RetrievedChunk], max_level: i64, k: usize) -> Vec<RetrievedChunk> {
        let Some(store) = &self.node.tabular else { return Vec::new() };
        let Ok(files) = store.files() else { return Vec::new() };
        let Ok(reader) = self.node.index.reader() else { return Vec::new() };
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for hit in chunks {
            let Ok(chunk_id) = hit.chunk_id.parse::<i64>() else { continue };
            let Ok(Some(loc)) = reader.chunk_location(chunk_id, max_level) else { continue };
            if !seen.insert((loc.source_id, loc.rel_path.clone())) {
                continue;
            }
            let Some(rec) = files
                .iter()
                .find(|f| f.source_id == loc.source_id && f.rel_path == loc.rel_path && f.level <= max_level)
            else {
                continue;
            };
            let Ok(cards) =
                store.file_cards(loc.source_id, &loc.rel_path, max_level, &tabular::card::CardOptions::default())
            else {
                continue;
            };
            for card in cards {
                // The card carries the verdict of the result that named its file.
                let matched = hit.metadata.get("match").and_then(Value::as_str).unwrap_or("weak");
                let metadata = card_metadata(&loc.rel_path, &card, matched);
                out.push(RetrievedChunk {
                    text: card.render(),
                    score: hit.score,
                    source: self.source_of(&loc.source_root, &loc.rel_path),
                    chunk_id: format!("table:{}", card.table),
                    level: from_index(rec.level),
                    vertical: Vertical::Tabular,
                    metadata,
                });
                if out.len() >= k {
                    return out;
                }
            }
        }
        out
    }

    fn sql(&self, sql: &str, level: Clearance, top_k: i64) -> Result<RetrievalOutput, RetrievalFailure> {
        let Some(store) = &self.node.tabular else { return Ok(RetrievalOutput::default()) };
        let max_level = to_index(level);
        let opts = tabular::sql::QueryOptions { max_level, max_rows: sql_max_rows(top_k), ..Default::default() };
        let result = match store.query(sql, &opts) {
            Ok(r) => r,
            // A refused or failed statement is an answer, not a node error: say why.
            Err(e) => {
                // A re-read spreadsheet that changed since it was indexed: not answered, and
                // queued for re-indexing, as stale text is.
                if let (tabular::sql::QueryError::Stale(files), Some(h)) = (&e, &self.tabular_stale) {
                    h(files.iter().map(|f| (f.source_id, f.rel_path.clone())).collect());
                }
                let metadata = sql_error_metadata(&e);
                return Ok(RetrievalOutput {
                    results: vec![RetrievedChunk {
                        text: format!("SQL not run: {e}"),
                        score: 0.0,
                        source: "sql".into(),
                        chunk_id: "sql:error".into(),
                        level: Clearance::MIN,
                        vertical: Vertical::Tabular,
                        metadata,
                    }],
                    source_names: Vec::new(),
                    match_state: None,
                });
            }
        };
        let files = store.files().unwrap_or_default();
        let level_of_result = result
            .tables
            .iter()
            .filter_map(|t| files.iter().find(|f| f.rel_path == t.rel_path).map(|f| f.level))
            .max()
            .unwrap_or(0)
            .min(max_level);
        let mut text = format!("Rows ({}):\n", result.rows.len());
        for row in &result.rows {
            let cells: Vec<String> =
                result.columns.iter().zip(row).map(|(c, v)| format!("{c}: {}", cell_text(v))).collect();
            text.push_str("  ");
            text.push_str(&cells.join(", "));
            text.push('\n');
        }
        let metadata = sql_result_metadata(&result);
        let source = result.tables.first().map(|t| t.rel_path.clone()).unwrap_or_else(|| "sql".into());
        Ok(RetrievalOutput {
            results: vec![RetrievedChunk {
                text,
                score: 1.0,
                source,
                chunk_id: "sql:result".into(),
                level: from_index(level_of_result),
                vertical: Vertical::Tabular,
                metadata,
            }],
            source_names: Vec::new(),
            match_state: None,
        })
    }

    fn schema(
        &self,
        request: &RetrieveRequest,
        level: Clearance,
        pin: &Option<Pin>,
    ) -> Result<RetrievalOutput, RetrievalFailure> {
        let Some(store) = &self.node.tabular else { return Ok(RetrievalOutput::default()) };
        let max_level = to_index(level);
        // `full` is an explicit request for the schema at the grant's level: every table the
        // grant may read, not only those a search touched.
        let full = request.schema_opts.is_some_and(|o| o.full);
        let cards = if full || request.query.trim().is_empty() {
            let names: Vec<String> = store.tables(max_level).unwrap_or_default().into_iter().map(|t| t.table).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            store.schema_cards(&refs, max_level, &tabular::card::CardOptions::default()).unwrap_or_default()
        } else {
            let resp = self.search(
                &request.query,
                QueryType::Search,
                20,
                level,
                vec![retrieve::Vertical::Text, retrieve::Vertical::Code],
                pin,
            )?;
            self.cards_for(&self.chunks(&resp, max_level), max_level, 20)
                .into_iter()
                .filter_map(|c| c.metadata.get("table").and_then(|t| t.as_str()).map(str::to_string))
                .collect::<Vec<_>>()
                .iter()
                .filter_map(|n| {
                    store.schema_cards(&[n.as_str()], max_level, &tabular::card::CardOptions::default()).ok()
                })
                .flatten()
                .collect()
        };
        if cards.is_empty() {
            return Ok(RetrievalOutput::default());
        }
        let text = cards.iter().map(|c| c.render()).collect::<Vec<_>>().join("\n\n");
        let level_max = store
            .files()
            .unwrap_or_default()
            .iter()
            .filter(|f| f.level <= max_level)
            .map(|f| f.level)
            .max()
            .unwrap_or(0);
        let mut metadata = Map::new();
        metadata.insert("kind".into(), json!("schema"));
        metadata.insert("tables".into(), json!(cards.iter().map(|c| c.table.clone()).collect::<Vec<_>>()));
        Ok(RetrievalOutput {
            results: vec![RetrievedChunk {
                text,
                score: 1.0,
                source: "schema".into(),
                chunk_id: "schema".into(),
                level: from_index(level_max),
                vertical: Vertical::Tabular,
                metadata,
            }],
            source_names: Vec::new(),
            match_state: None,
        })
    }
}

impl RetrievalHandler for Handler {
    fn retrieve(&self, request: &RetrieveRequest, ctx: &RetrievalContext) -> Result<RetrievalOutput, RetrievalFailure> {
        let level = ctx.level;
        let max_level = to_index(level);
        let k = usize::try_from(request.top_k).unwrap_or(5);
        // File-name mentions, resolved among files at or below the grant only (mentions.rs).
        let pin = mentions::resolve(&self.node, &request.source_mentions, max_level);
        match request.mode {
            Mode::Sql => {
                let Some(sql) = request.sql.as_deref() else { return Ok(RetrievalOutput::default()) };
                self.sql(sql, level, request.top_k)
            }
            Mode::Schema => self.schema(request, level, &pin),
            Mode::Sources => {
                let resp = self.search(
                    &request.query,
                    request.query_type,
                    k,
                    level,
                    vec![retrieve::Vertical::Text, retrieve::Vertical::Code],
                    &pin,
                )?;
                let mut names = Vec::new();
                for c in self.chunks(&resp, max_level) {
                    if !names.contains(&c.source) {
                        names.push(c.source);
                    }
                }
                Ok(RetrievalOutput { results: Vec::new(), source_names: names, match_state: None })
            }
            Mode::Search => {
                let mut wanted: Vec<retrieve::Vertical> = Vec::new();
                for v in &request.verticals {
                    match v {
                        Vertical::Text => wanted.push(retrieve::Vertical::Text),
                        Vertical::Code => wanted.push(retrieve::Vertical::Code),
                        Vertical::Tabular => {}
                    }
                }
                let wanted_any = !wanted.is_empty();
                let mut results = Vec::new();
                let mut state: Option<Option<MatchState>> = None;
                if wanted_any {
                    let resp = self.search(&request.query, request.query_type, k, level, wanted, &pin)?;
                    results.extend(self.chunks(&resp, max_level));
                    state = Some(state_of(&resp));
                }
                if ctx.cancel.is_cancelled() {
                    return Err(RetrievalFailure("cancelled".into()));
                }
                if request.verticals.contains(&Vertical::Tabular) && self.node.tabular.is_some() {
                    // Tabular files are indexed as text too; the files of the hits returned above
                    // name the tables (RFC §10: cards only for tables the results touch). With
                    // tabular alone: the top k of one search, whose verdict is the response's.
                    let touched = if wanted_any {
                        results.clone()
                    } else {
                        let resp = self.search(
                            &request.query,
                            request.query_type,
                            k,
                            level,
                            vec![retrieve::Vertical::Text, retrieve::Vertical::Code],
                            &pin,
                        )?;
                        state = Some(state_of(&resp));
                        self.chunks(&resp, max_level)
                    };
                    results.extend(self.cards_for(&touched, max_level, k));
                }
                // `relay::retrieval::shape` turns a match or weak answer left empty into no_match.
                Ok(RetrievalOutput { results, source_names: Vec::new(), match_state: state.flatten() })
            }
        }
    }
}
