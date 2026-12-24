//! Size limits shared with the cloud (`swarm_contracts.limits`).

/// One search's query.
pub const MAX_QUERY_CHARS: usize = 1_000;
/// Named entities in one request.
pub const MAX_ENTITIES: usize = 10;
/// One entity's value.
pub const MAX_ENTITY_CHARS: usize = 200;
/// Document names one request may mention.
pub const MAX_SOURCE_MENTIONS: usize = 20;
/// A document name.
pub const MAX_SOURCE_NAME_CHARS: usize = 512;
/// The most results a request may ask for.
pub const MAX_TOP_K: usize = 50;
/// The most results one node returns.
pub const MAX_RESULTS_PER_NODE: usize = 50;
/// One result's text.
pub const MAX_CHUNK_CHARS: usize = 20_000;
/// One SQL statement.
pub const MAX_SQL_CHARS: usize = 8_000;
/// Document names one node may list in `sources` mode.
pub const MAX_SOURCES_PER_NODE: usize = 2_000;
