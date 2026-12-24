// The pipeline's limits from swarm_contracts/limits.py (test/limits.test.ts pins each),
// beside the ones @swarm/contracts already carries for the browser's socket.

export { MAX_ANSWER_CHARS, MAX_EVENT_CHARS, MAX_RESULTS_PER_NODE, MAX_TURN_CHARS } from "@swarm/contracts";

export const MAX_PROMPT_TOKENS = 4_000;
export const MAX_QUERY_CHARS = 1_000;
export const MAX_SEARCH_QUERIES = 3;
export const MAX_ENTITIES = 10;
export const MAX_ENTITY_CHARS = 200;
export const MAX_SOURCE_MENTIONS = 20;
export const MAX_SOURCE_NAME_CHARS = 512;
export const MAX_TOP_K = 50;
export const MAX_SQL_CHARS = 8_000;
export const MAX_SOURCES_PER_ANSWER = 200;
export const MAX_SNIPPET_CHARS = 1_000;
