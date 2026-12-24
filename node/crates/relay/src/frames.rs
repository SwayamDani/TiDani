//! The frames of the node protocol (`swarm_contracts.aligner`, `node-protocol-v2`), both
//! directions, judged as the shared models judge them.
//!
//! Every contract frame carries `v: 2` (filled in when absent; any other value is refused)
//! and refuses unknown fields. Ids are canonicalised UUIDs, levels canonical clearances.
//! The relay's control frames (`ping`, `restart`, `watch_start`, ...) are not in the
//! contract: the Python client reads only their `type`, and so does [`Inbound::parse`].
//!
//! Numbers follow JSON-mode validation: an integer field takes a JSON integer or a float
//! with no fraction (`7.0`), and nothing else. The Python client validates frames in
//! pydantic's lax Python mode, which would also take `"7"`; that is refused here (README,
//! "Differences").

use std::collections::BTreeMap;
use std::marker::PhantomData;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::clearance::Clearance;
use crate::ids::de_uuid;
use crate::limits::*;

/// A frame (or part of one) that the contract refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid frame: {0}")]
pub struct FrameError(pub String);

pub(crate) fn invalid(why: impl Into<String>) -> FrameError {
    FrameError(why.into())
}

/// Characters, as Python's `len` counts them.
pub(crate) fn chars(text: &str) -> usize {
    text.chars().count()
}

/// An integer as JSON-mode validation reads one: an integer, or a float with no fraction.
pub(crate) fn whole_number(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().or_else(|| {
            let f = n.as_f64()?;
            // Strictly inside i64's range: 2^63 is representable as f64 but not as i64.
            const TWO_63: f64 = 9_223_372_036_854_775_808.0;
            (f.fract() == 0.0 && (-TWO_63..TWO_63).contains(&f)).then_some(f as i64)
        }),
        _ => None,
    }
}

pub(crate) fn de_whole<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    whole_number(&value).ok_or_else(|| D::Error::custom("not an integer"))
}

/// The `v` field: always 2.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct V2;

impl Serialize for V2 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(2)
    }
}

impl<'de> Deserialize<'de> for V2 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::Number(n) if n.as_u64() == Some(2) => Ok(V2),
            _ => Err(D::Error::custom("unsupported protocol version")),
        }
    }
}

/// The name of a frame type, for [`Tag`].
pub trait TagName {
    /// The `type` value.
    const NAME: &'static str;
}

/// The `type` field of a frame: always its own name (filled in when absent).
pub struct Tag<K>(PhantomData<K>);

impl<K> Clone for Tag<K> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<K> Copy for Tag<K> {}
impl<K> Default for Tag<K> {
    fn default() -> Self {
        Tag(PhantomData)
    }
}
impl<K> PartialEq for Tag<K> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl<K> Eq for Tag<K> {}
impl<K: TagName> std::fmt::Debug for Tag<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(K::NAME)
    }
}
impl<K: TagName> Serialize for Tag<K> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(K::NAME)
    }
}
impl<'de, K: TagName> Deserialize<'de> for Tag<K> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::String(s) if s == K::NAME => Ok(Tag(PhantomData)),
            _ => Err(D::Error::custom(format!("type is not {}", K::NAME))),
        }
    }
}

macro_rules! tag {
    ($marker:ident, $name:literal) => {
        #[doc = concat!("The `", $name, "` frame type.")]
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $marker {}
        impl TagName for $marker {
            const NAME: &'static str = $name;
        }
    };
}

tag!(NodeConfigType, "node_config");
tag!(ManifestVersionType, "manifest_version");
tag!(RetrieveType, "retrieve");
tag!(RetrieveResponseType, "retrieve_response");
tag!(NodeStatsType, "node_stats");
tag!(NodeProfileType, "node_profile");

// ---------------------------------------------------------------------------------------
// Server -> node
// ---------------------------------------------------------------------------------------

/// Server → node: who the server says this node is, and its floor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    /// Always 2.
    #[serde(default)]
    pub v: V2,
    /// `node_config`.
    #[serde(rename = "type", default)]
    pub kind: Tag<NodeConfigType>,
    /// The node's workspace.
    #[serde(deserialize_with = "de_uuid")]
    pub org_id: String,
    /// The node.
    #[serde(deserialize_with = "de_uuid")]
    pub node_id: String,
    /// The lowest level a grant for this node may carry.
    pub floor: Clearance,
    /// Who signs this node's grants.
    pub issuer: String,
}

impl NodeConfig {
    fn check(&self) -> Result<(), FrameError> {
        let n = chars(&self.issuer);
        if !(1..=200).contains(&n) {
            return Err(invalid("issuer length"));
        }
        Ok(())
    }
}

/// Server → node: the current version of this node's classifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestVersion {
    /// Always 2.
    #[serde(default)]
    pub v: V2,
    /// `manifest_version`.
    #[serde(rename = "type", default)]
    pub kind: Tag<ManifestVersionType>,
    /// The version; never negative.
    #[serde(deserialize_with = "de_whole")]
    pub version: i64,
}

impl ManifestVersion {
    fn check(&self) -> Result<(), FrameError> {
        if self.version < 0 {
            return Err(invalid("negative version"));
        }
        Ok(())
    }
}

/// A retrieval's mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Chunks matching the query.
    #[default]
    Search,
    /// The tabular schema, as one chunk.
    Schema,
    /// Run SQL against the node's tables.
    Sql,
    /// The names of the documents a search ranks highest.
    Sources,
}

/// How a query is to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum QueryType {
    /// Ordinary search.
    #[default]
    Search,
    /// Diversified.
    Broad,
    /// Keyword.
    Keyword,
    /// Aggregate.
    Aggregate,
}

/// One of the node's verticals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Vertical {
    /// Documents and prose.
    Text,
    /// Source code.
    Code,
    /// Spreadsheets and tables.
    Tabular,
}

/// How much of a node's tabular schema to return.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaOptions {
    /// Every table and column, not only those relevant to the query.
    #[serde(default, deserialize_with = "de_bool")]
    pub full: bool,
    /// Include sample cell values.
    #[serde(default, deserialize_with = "de_bool")]
    pub sample_values: bool,
}

fn de_bool<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    bool::deserialize(deserializer)
}

fn default_top_k() -> i64 {
    5
}

fn default_verticals() -> Vec<Vertical> {
    vec![Vertical::Text, Vertical::Code, Vertical::Tabular]
}

/// One retrieval against one node (`swarm_contracts.retrieve.RetrieveRequest`). It carries no
/// clearance: the level comes only from the grant beside it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrieveRequest {
    /// What to do.
    #[serde(default)]
    pub mode: Mode,
    /// The query, at most [`MAX_QUERY_CHARS`] characters.
    pub query: String,
    /// How many results, 1 to [`MAX_TOP_K`].
    #[serde(default = "default_top_k", deserialize_with = "de_whole")]
    pub top_k: i64,
    /// How to read the query.
    #[serde(default)]
    pub query_type: QueryType,
    /// Which verticals to search: 1 to 3 entries.
    #[serde(default = "default_verticals")]
    pub verticals: Vec<Vertical>,
    /// The orchestrator's reading of the question.
    #[serde(default)]
    pub intent: Option<String>,
    /// Named entities in the question.
    #[serde(default)]
    pub entities: BTreeMap<String, String>,
    /// Document names to narrow a search to.
    #[serde(default)]
    pub source_mentions: Vec<String>,
    /// SQL, in `sql` mode only.
    #[serde(default)]
    pub sql: Option<String>,
    /// Schema options, in `schema` mode only.
    #[serde(default)]
    pub schema_opts: Option<SchemaOptions>,
}

impl RetrieveRequest {
    /// The contract's limits and its mode rules (`_mode_matches_fields`).
    pub fn check(&self) -> Result<(), FrameError> {
        if chars(&self.query) > MAX_QUERY_CHARS {
            return Err(invalid("query too long"));
        }
        if !(1..=MAX_TOP_K as i64).contains(&self.top_k) {
            return Err(invalid("top_k out of range"));
        }
        if !(1..=3).contains(&self.verticals.len()) {
            return Err(invalid("verticals"));
        }
        if self.intent.as_deref().is_some_and(|i| chars(i) > 200) {
            return Err(invalid("intent too long"));
        }
        if self.entities.len() > MAX_ENTITIES
            || self.entities.iter().any(|(k, v)| chars(k) > 100 || chars(v) > MAX_ENTITY_CHARS)
        {
            return Err(invalid("entities"));
        }
        if self.source_mentions.len() > MAX_SOURCE_MENTIONS
            || self.source_mentions.iter().any(|s| !(1..=MAX_SOURCE_NAME_CHARS).contains(&chars(s)))
        {
            return Err(invalid("source_mentions"));
        }
        if self.sql.as_deref().is_some_and(|s| !(1..=MAX_SQL_CHARS).contains(&chars(s))) {
            return Err(invalid("sql length"));
        }
        if (self.mode == Mode::Sql) != self.sql.is_some() {
            return Err(invalid("sql is required in sql mode and forbidden otherwise"));
        }
        if self.schema_opts.is_some() && self.mode != Mode::Schema {
            return Err(invalid("schema_opts is only valid in schema mode"));
        }
        if self.mode == Mode::Sources && self.query.trim().is_empty() {
            return Err(invalid("sources mode needs a query"));
        }
        Ok(())
    }
}

/// Server → node: one retrieval, authorised by `grant`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlignerRetrieve {
    /// Always 2.
    #[serde(default)]
    pub v: V2,
    /// `retrieve`.
    #[serde(rename = "type", default)]
    pub kind: Tag<RetrieveType>,
    /// The id the answer must carry.
    #[serde(deserialize_with = "de_uuid")]
    pub request_id: String,
    /// The signed grant, 1 to 4096 characters.
    pub grant: String,
    /// What to retrieve.
    pub payload: RetrieveRequest,
}

impl AlignerRetrieve {
    fn check(&self) -> Result<(), FrameError> {
        if !(1..=4096).contains(&chars(&self.grant)) {
            return Err(invalid("grant length"));
        }
        self.payload.check()
    }
}

// ---------------------------------------------------------------------------------------
// Node -> server
// ---------------------------------------------------------------------------------------

/// One result from a node (`swarm_contracts.retrieve.RetrievedChunk`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievedChunk {
    /// The text, at most [`MAX_CHUNK_CHARS`] characters.
    pub text: String,
    /// Relevance.
    pub score: f64,
    /// The document, 1 to [`MAX_SOURCE_NAME_CHARS`] characters.
    pub source: String,
    /// A stable id, 1 to 200 characters.
    pub chunk_id: String,
    /// The level the content carries.
    pub level: Clearance,
    /// Which vertical found it.
    pub vertical: Vertical,
    /// Anything else, as JSON.
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

impl RetrievedChunk {
    /// The contract's limits.
    pub fn check(&self) -> Result<(), FrameError> {
        if chars(&self.text) > MAX_CHUNK_CHARS {
            return Err(invalid("chunk text too long"));
        }
        if !(1..=MAX_SOURCE_NAME_CHARS).contains(&chars(&self.source)) {
            return Err(invalid("chunk source length"));
        }
        if !(1..=200).contains(&chars(&self.chunk_id)) {
            return Err(invalid("chunk id length"));
        }
        Ok(())
    }
}

/// Why a retrieval was refused. Never exception text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    /// The grant did not verify.
    GrantRejected,
    /// The node has no identity, or no `node_config` yet.
    NotConfigured,
    /// The retrieve frame did not validate.
    BadRequest,
    /// Every worker is busy and the queue is full.
    Busy,
    /// The retrieval failed or ran past its time.
    NodeError,
}

/// A node's verdict on a whole search (`swarm_contracts.retrieve.MatchState`, RFC 0002 §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchState {
    /// Something here is a match on its own.
    Match,
    /// Nothing is, but the question is on a topic this node holds: the results are candidates
    /// for the cloud's reranker.
    Weak,
    /// Nothing here is on the question's topic: served, with no results.
    NoMatch,
}

/// Node → server: the answer to one [`AlignerRetrieve`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlignerRetrieveResponse {
    /// Always 2.
    #[serde(default)]
    pub v: V2,
    /// `retrieve_response`.
    #[serde(rename = "type", default)]
    pub kind: Tag<RetrieveResponseType>,
    /// The request this answers.
    #[serde(deserialize_with = "de_uuid")]
    pub request_id: String,
    /// Whether it was served.
    pub ok: bool,
    /// At most [`MAX_RESULTS_PER_NODE`] results.
    #[serde(default)]
    pub results: Vec<RetrievedChunk>,
    /// At most [`MAX_SOURCES_PER_NODE`] document names.
    #[serde(default)]
    pub source_names: Vec<String>,
    /// Why `ok` is false.
    #[serde(default)]
    pub error: Option<RefusalReason>,
    /// The verdict on a `search`; `None` (null) when unknown or another mode. Only on a served
    /// answer; `no_match` carries no results.
    #[serde(default)]
    pub match_state: Option<MatchState>,
}

/// The nil UUID, which matches no request: what a refusal for an unreadable id carries.
pub const NIL_REQUEST_ID: &str = "00000000-0000-0000-0000-000000000000";

impl AlignerRetrieveResponse {
    /// A refusal. A request id that is not a UUID is answered with the nil UUID.
    pub fn refusal(request_id: &str, reason: RefusalReason) -> Self {
        let request_id = crate::ids::canonical_uuid(request_id).unwrap_or_else(|_| NIL_REQUEST_ID.to_string());
        AlignerRetrieveResponse {
            v: V2,
            kind: Tag::default(),
            request_id,
            ok: false,
            results: Vec::new(),
            source_names: Vec::new(),
            error: Some(reason),
            match_state: None,
        }
    }

    /// The contract's limits.
    pub fn check(&self) -> Result<(), FrameError> {
        if self.results.len() > MAX_RESULTS_PER_NODE {
            return Err(invalid("too many results"));
        }
        if self.source_names.len() > MAX_SOURCES_PER_NODE
            || self.source_names.iter().any(|s| !(1..=MAX_SOURCE_NAME_CHARS).contains(&chars(s)))
        {
            return Err(invalid("source_names"));
        }
        if self.match_state.is_some() && !self.ok {
            return Err(invalid("match_state is only on a served answer"));
        }
        if self.match_state == Some(MatchState::NoMatch) && (!self.results.is_empty() || !self.source_names.is_empty())
        {
            return Err(invalid("a no_match answer carries no results"));
        }
        self.results.iter().try_for_each(RetrievedChunk::check)
    }
}

/// Bands in a `node_stats` or `node_profile` frame.
pub const MAX_STATS_BANDS: usize = 8;
/// File types in one `node_stats` band.
pub const MAX_STATS_FILE_TYPES: usize = 64;
/// Centroids in one `node_profile` band.
pub const MAX_PROFILE_CENTROIDS: usize = 4;
/// The largest embedding dimension a `node_profile` may carry.
pub const MAX_PROFILE_DIMENSION: i64 = 1024;
const MAX_CENTROID_CHARS: usize = ((MAX_PROFILE_DIMENSION as usize) * 4).div_ceil(3);

/// A file type in `node_stats`: `^(\.[a-z0-9]{1,10}|other)$`.
pub fn is_file_type(text: &str) -> bool {
    if text == "other" {
        return true;
    }
    let Some(ext) = text.strip_prefix('.') else { return false };
    (1..=10).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// The files a node holds whose lowest level is between `lo` and `hi`, counted by type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatsBand {
    /// The band's lowest level.
    pub lo: Clearance,
    /// The band's highest level.
    pub hi: Clearance,
    /// File counts by type.
    pub files: BTreeMap<String, u64>,
}

/// Node → server: file-type counts per band of the node's own levels (RFC 0001 §10.2, tier 0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeStats {
    /// Always 2.
    #[serde(default)]
    pub v: V2,
    /// `node_stats`.
    #[serde(rename = "type", default)]
    pub kind: Tag<NodeStatsType>,
    /// At most [`MAX_STATS_BANDS`], ascending without overlap.
    pub bands: Vec<StatsBand>,
}

pub(crate) fn ascending<'a>(bands: impl Iterator<Item = (Clearance, Clearance)> + 'a) -> Result<(), FrameError> {
    let mut previous: Option<Clearance> = None;
    for (lo, hi) in bands {
        if hi < lo {
            return Err(invalid("a band's hi is below its lo"));
        }
        if previous.is_some_and(|p| lo <= p) {
            return Err(invalid("bands must ascend without overlapping"));
        }
        previous = Some(hi);
    }
    Ok(())
}

impl NodeStats {
    /// Stats with these bands.
    pub fn new(bands: Vec<StatsBand>) -> Self {
        NodeStats { v: V2, kind: Tag::default(), bands }
    }

    /// The contract's limits and ordering.
    pub fn check(&self) -> Result<(), FrameError> {
        if self.bands.len() > MAX_STATS_BANDS {
            return Err(invalid("too many bands"));
        }
        for band in &self.bands {
            if band.files.len() > MAX_STATS_FILE_TYPES || !band.files.keys().all(|k| is_file_type(k)) {
                return Err(invalid("file types"));
            }
        }
        ascending(self.bands.iter().map(|b| (b.lo, b.hi)))
    }
}

/// Averaged embeddings of the chunks whose level is between `lo` and `hi`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileBand {
    /// The band's lowest level.
    pub lo: Clearance,
    /// The band's highest level.
    pub hi: Clearance,
    /// 1 to [`MAX_PROFILE_CENTROIDS`] centroids, int8 in base64url without padding.
    pub centroids: Vec<String>,
}

/// Node → server: what a node's chunks are about, per band (RFC 0001 §10.2, tier 0).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeProfile {
    /// Always 2.
    #[serde(default)]
    pub v: V2,
    /// `node_profile`.
    #[serde(rename = "type", default)]
    pub kind: Tag<NodeProfileType>,
    /// The embedding model, 1 to 200 characters.
    pub model: String,
    /// The embedding dimension, 1 to [`MAX_PROFILE_DIMENSION`].
    #[serde(deserialize_with = "de_whole")]
    pub dimension: i64,
    /// At most [`MAX_STATS_BANDS`], ascending without overlap; none means nothing to say.
    pub bands: Vec<ProfileBand>,
}

impl NodeProfile {
    /// A profile with these bands.
    pub fn new(model: String, dimension: i64, bands: Vec<ProfileBand>) -> Self {
        NodeProfile { v: V2, kind: Tag::default(), model, dimension, bands }
    }

    /// The contract's limits and ordering.
    pub fn check(&self) -> Result<(), FrameError> {
        if !(1..=200).contains(&chars(&self.model)) {
            return Err(invalid("model length"));
        }
        if !(1..=MAX_PROFILE_DIMENSION).contains(&self.dimension) {
            return Err(invalid("dimension"));
        }
        if self.bands.len() > MAX_STATS_BANDS {
            return Err(invalid("too many bands"));
        }
        let expected = (self.dimension as usize * 4).div_ceil(3);
        for band in &self.bands {
            if !(1..=MAX_PROFILE_CENTROIDS).contains(&band.centroids.len()) {
                return Err(invalid("centroid count"));
            }
            for c in &band.centroids {
                let base64url = !c.is_empty() && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
                if !base64url || c.len() > MAX_CENTROID_CHARS || c.len() != expected {
                    return Err(invalid("centroid"));
                }
            }
        }
        ascending(self.bands.iter().map(|b| (b.lo, b.hi)))
    }
}

/// Parse and validate a frame of type `T` from JSON.
pub fn from_value<T>(value: Value) -> Result<T, FrameError>
where
    T: for<'de> Deserialize<'de> + Checked,
{
    let frame: T = serde_json::from_value(value).map_err(|e| FrameError(e.to_string()))?;
    frame.validate()?;
    Ok(frame)
}

/// A frame with rules beyond its shape.
pub trait Checked {
    /// The contract's limits and rules.
    fn validate(&self) -> Result<(), FrameError>;
}

impl Checked for NodeConfig {
    fn validate(&self) -> Result<(), FrameError> {
        self.check()
    }
}
impl Checked for ManifestVersion {
    fn validate(&self) -> Result<(), FrameError> {
        self.check()
    }
}
impl Checked for AlignerRetrieve {
    fn validate(&self) -> Result<(), FrameError> {
        self.check()
    }
}
impl Checked for AlignerRetrieveResponse {
    fn validate(&self) -> Result<(), FrameError> {
        self.check()
    }
}
impl Checked for NodeStats {
    fn validate(&self) -> Result<(), FrameError> {
        self.check()
    }
}
impl Checked for NodeProfile {
    fn validate(&self) -> Result<(), FrameError> {
        self.check()
    }
}

/// A server → node contract frame (`ServerToAligner`, discriminated by `type`).
#[derive(Debug, Clone, PartialEq)]
pub enum ServerToNode {
    /// `node_config`.
    NodeConfig(NodeConfig),
    /// `manifest_version`.
    ManifestVersion(ManifestVersion),
    /// `retrieve`.
    Retrieve(AlignerRetrieve),
}

impl ServerToNode {
    /// `parse_server_to_aligner`: the discriminator is required and must name one of the three.
    pub fn parse(value: Value) -> Result<Self, FrameError> {
        match value.get("type").and_then(Value::as_str) {
            Some("node_config") => from_value(value).map(ServerToNode::NodeConfig),
            Some("manifest_version") => from_value(value).map(ServerToNode::ManifestVersion),
            Some("retrieve") => from_value(value).map(ServerToNode::Retrieve),
            _ => Err(invalid("unknown or missing type")),
        }
    }

    /// The frame as JSON.
    pub fn to_value(&self) -> Value {
        let result = match self {
            ServerToNode::NodeConfig(f) => serde_json::to_value(f),
            ServerToNode::ManifestVersion(f) => serde_json::to_value(f),
            ServerToNode::Retrieve(f) => serde_json::to_value(f),
        };
        result.unwrap_or(Value::Null)
    }
}

/// What the relay client makes of one text message from the server.
///
/// Mirrors `AlignRelayClient._handle`: dispatch is on `type` alone; a frame whose type is
/// unknown (or missing) is ignored. A contract frame that fails validation is kept as an
/// error, because the client answers an unreadable `retrieve` (with `bad_request`) and
/// logs the others.
#[derive(Debug)]
pub enum Inbound {
    /// `{"type": "ping"}`: answer `pong`.
    Ping,
    /// `node_config`.
    NodeConfig(Result<NodeConfig, FrameError>),
    /// `retrieve`, with the raw `request_id` for a refusal when it does not validate.
    Retrieve {
        /// The `request_id` as sent, or empty.
        raw_request_id: String,
        /// The frame, or why it is unreadable.
        frame: Result<Box<AlignerRetrieve>, FrameError>,
    },
    /// `manifest_version`.
    ManifestVersion(Result<ManifestVersion, FrameError>),
    /// `routing_key`: the key the node's routing filters are keyed with.
    RoutingKey(Result<crate::routing::RoutingKey, FrameError>),
    /// `manifest_update`: rules inline, from a server before P3.3.
    ManifestUpdate(Value),
    /// Cycle the relay connection only.
    Restart,
    /// Exit the process for the supervisor to respawn.
    FullRestart,
    /// An admin is watching: forward log lines.
    WatchStart,
    /// Nobody is watching: stop forwarding.
    WatchStop,
    /// Leave the mesh: close and do not reconnect.
    Deregister,
    /// Not JSON, not an object, or a type the node does not know.
    Ignored,
}

impl Inbound {
    /// Read one text message.
    pub fn parse(text: &str) -> Inbound {
        let Ok(value) = serde_json::from_str::<Value>(text) else { return Inbound::Ignored };
        let Some(kind) = value.as_object().map(|o| o.get("type").and_then(Value::as_str).unwrap_or("").to_string())
        else {
            return Inbound::Ignored;
        };
        match kind.as_str() {
            "ping" => Inbound::Ping,
            "node_config" => Inbound::NodeConfig(from_value(value)),
            "retrieve" => {
                let raw_request_id = match value.get("request_id") {
                    Some(Value::String(s)) => s.clone(),
                    _ => String::new(),
                };
                Inbound::Retrieve { raw_request_id, frame: from_value(value).map(Box::new) }
            }
            "manifest_version" => Inbound::ManifestVersion(from_value(value)),
            "routing_key" => Inbound::RoutingKey(from_value(value)),
            "manifest_update" => Inbound::ManifestUpdate(value),
            "restart" => Inbound::Restart,
            "full_restart" => Inbound::FullRestart,
            "watch_start" => Inbound::WatchStart,
            "watch_stop" => Inbound::WatchStop,
            "deregister" => Inbound::Deregister,
            _ => Inbound::Ignored,
        }
    }
}

/// `{"type": "ping"}`, the node's presence ping.
pub const PING: &str = r#"{"type": "ping"}"#;
/// `{"type": "pong"}`, the answer to the server's `ping`.
pub const PONG: &str = r#"{"type": "pong"}"#;

/// `{"type": "log_line", "line", "ts", "phase"?}`: one line of the node's log, sent while watched.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogLine {
    #[serde(rename = "type")]
    kind: &'static str,
    /// The formatted line.
    pub line: String,
    /// Unix time, seconds.
    pub ts: f64,
    /// `ready` on the line marking the node ready to serve.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<&'static str>,
}

impl LogLine {
    /// A log line.
    pub fn new(line: String, ts: f64, phase: Option<&'static str>) -> Self {
        LogLine { kind: "log_line", line, ts, phase }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::grants::GrantClaims;
    use crate::testing::shared_json;

    fn judge(schema: &str, frame: Value) -> Result<Value, FrameError> {
        fn dump<T: Serialize>(t: T) -> Value {
            serde_json::to_value(t).unwrap()
        }
        match schema {
            "node-protocol-v2/server_to_node" => ServerToNode::parse(frame).map(|f| f.to_value()),
            "node-protocol-v2/node_to_server" => from_value::<AlignerRetrieveResponse>(frame).map(dump),
            "node-protocol-v2/node_stats" => from_value::<NodeStats>(frame).map(dump),
            "node-protocol-v2/node_profile" => from_value::<NodeProfile>(frame).map(dump),
            "node-protocol-v2/grant_claims" => GrantClaims::from_json(frame).map(dump),
            other => panic!("no adapter for {other}"),
        }
    }

    #[test]
    fn every_node_protocol_vector_is_judged_as_the_contract_judges_it() {
        let v = shared_json("vectors/frames.json");
        let mut seen = 0;
        for case in v["cases"].as_array().unwrap() {
            let schema = case["schema"].as_str().unwrap();
            if !schema.starts_with("node-protocol-v2/") {
                continue;
            }
            seen += 1;
            let name = case["name"].as_str().unwrap();
            let outcome = judge(schema, case["frame"].clone());
            if case["valid"].as_bool().unwrap() {
                assert_eq!(outcome.expect(name), case["parsed"], "{name}");
            } else {
                assert!(outcome.is_err(), "{name} should be refused");
            }
        }
        assert!(seen >= 30, "only {seen} node-protocol vectors");
    }

    #[test]
    fn the_version_field_is_filled_and_checked() {
        let ok = serde_json::json!({"type": "manifest_version", "version": 3});
        assert_eq!(from_value::<ManifestVersion>(ok).unwrap().version, 3);
        for v in [serde_json::json!(1), serde_json::json!(3), serde_json::json!("2"), serde_json::json!(null)] {
            let frame = serde_json::json!({"type": "manifest_version", "version": 3, "v": v});
            assert!(from_value::<ManifestVersion>(frame).is_err(), "{v}");
        }
        let whole = serde_json::json!({"type": "manifest_version", "version": 3.0});
        assert_eq!(from_value::<ManifestVersion>(whole).unwrap().version, 3);
        let string = serde_json::json!({"type": "manifest_version", "version": "3"});
        assert!(from_value::<ManifestVersion>(string).is_err());
    }

    #[test]
    fn retrieve_requests_obey_their_limits_and_mode_rules() {
        let base = serde_json::json!({"query": "q"});
        let ok = |patch: Value| {
            let mut v = base.clone();
            for (k, val) in patch.as_object().unwrap() {
                v[k] = val.clone();
            }
            serde_json::from_value::<RetrieveRequest>(v).map_err(|e| FrameError(e.to_string())).and_then(|r| r.check())
        };
        assert!(ok(serde_json::json!({})).is_ok());
        assert!(ok(serde_json::json!({"query": "x".repeat(1000)})).is_ok());
        assert!(ok(serde_json::json!({"query": "é".repeat(1000)})).is_ok(), "characters, not bytes");
        for bad in [
            serde_json::json!({"query": "x".repeat(1001)}),
            serde_json::json!({"top_k": 0}),
            serde_json::json!({"top_k": 51}),
            serde_json::json!({"top_k": null}),
            serde_json::json!({"verticals": []}),
            serde_json::json!({"verticals": ["text", "code", "tabular", "text"]}),
            serde_json::json!({"verticals": ["images"]}),
            serde_json::json!({"mode": "sql"}),
            serde_json::json!({"sql": "select 1"}),
            serde_json::json!({"mode": "search", "schema_opts": {}}),
            serde_json::json!({"mode": "sources", "query": "  "}),
            serde_json::json!({"mode": "schema", "schema_opts": {"full": true, "other": 1}}),
            serde_json::json!({"source_mentions": [""]}),
            serde_json::json!({"entities": {"k": "v".repeat(201)}}),
            serde_json::json!({"unknown": 1}),
            serde_json::json!({"mode": "probe"}),
        ] {
            assert!(ok(bad.clone()).is_err(), "{bad}");
        }
        assert!(ok(serde_json::json!({"mode": "sql", "sql": "select 1"})).is_ok());
        assert!(ok(serde_json::json!({"mode": "schema", "schema_opts": {"full": true}})).is_ok());
    }

    #[test]
    fn inbound_dispatch_is_on_type_alone() {
        assert!(matches!(Inbound::parse("not json"), Inbound::Ignored));
        assert!(matches!(Inbound::parse("[1]"), Inbound::Ignored));
        assert!(matches!(Inbound::parse(r#"{"type": "nope"}"#), Inbound::Ignored));
        assert!(matches!(Inbound::parse(r#"{"v": 2}"#), Inbound::Ignored));
        assert!(matches!(Inbound::parse(r#"{"type": 5}"#), Inbound::Ignored));
        assert!(matches!(Inbound::parse(r#"{"type": "ping", "extra": 1}"#), Inbound::Ping));
        assert!(matches!(Inbound::parse(r#"{"type": "restart"}"#), Inbound::Restart));
        assert!(matches!(Inbound::parse(r#"{"type": "full_restart"}"#), Inbound::FullRestart));
        assert!(matches!(Inbound::parse(r#"{"type": "watch_start"}"#), Inbound::WatchStart));
        assert!(matches!(Inbound::parse(r#"{"type": "watch_stop"}"#), Inbound::WatchStop));
        assert!(matches!(Inbound::parse(r#"{"type": "deregister"}"#), Inbound::Deregister));
        assert!(matches!(Inbound::parse(r#"{"type": "manifest_update", "entries": []}"#), Inbound::ManifestUpdate(_)));
        match Inbound::parse(r#"{"type": "node_config", "v": 2, "org_id": "x"}"#) {
            Inbound::NodeConfig(Err(_)) => {}
            other => panic!("{other:?}"),
        }
        match Inbound::parse(r#"{"type": "retrieve", "request_id": "abc"}"#) {
            Inbound::Retrieve { raw_request_id, frame: Err(_) } => assert_eq!(raw_request_id, "abc"),
            other => panic!("{other:?}"),
        }
        // Duplicate keys: the last one wins, as json.loads does.
        match Inbound::parse(r#"{"type": "manifest_version", "version": 1, "version": 4}"#) {
            Inbound::ManifestVersion(Ok(m)) => assert_eq!(m.version, 4),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_refusal_carries_the_canonical_or_the_nil_id() {
        let r = AlignerRetrieveResponse::refusal("9A8B7C6D-5E4F-4A3B-8C2D-1E0F9A8B7C6D", RefusalReason::Busy);
        assert_eq!(r.request_id, "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d");
        let r = AlignerRetrieveResponse::refusal("x", RefusalReason::BadRequest);
        assert_eq!(r.request_id, NIL_REQUEST_ID);
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"v": 2, "type": "retrieve_response", "request_id": NIL_REQUEST_ID, "ok": false,
                               "results": [], "source_names": [], "error": "bad_request", "match_state": null})
        );
    }

    #[test]
    fn control_frames_are_spelled_as_the_python_client_spells_them() {
        assert_eq!(serde_json::from_str::<Value>(PING).unwrap(), serde_json::json!({"type": "ping"}));
        assert_eq!(serde_json::from_str::<Value>(PONG).unwrap(), serde_json::json!({"type": "pong"}));
        let line = serde_json::to_value(LogLine::new("x".into(), 1.5, Some("ready"))).unwrap();
        assert_eq!(line, serde_json::json!({"type": "log_line", "line": "x", "ts": 1.5, "phase": "ready"}));
    }
}
