"""Size limits enforced by the shared models (REMEDIATION_PLAN.md P7.11).

They live in one place so the server, orchestrator and aligner agree on what
is too big, and a frame that passes validation on one side passes on the other.
"""

from __future__ import annotations

# A person's message. The orchestrator also counts it in the answer model's
# tokens (MAX_PROMPT_TOKENS); the character cap is the guard every service can
# check without a tokenizer (about four characters per token).
MAX_PROMPT_TOKENS = 4_000
MAX_PROMPT_CHARS = 16_000
MAX_TURNS = 50
MAX_TURN_CHARS = 32_000
MAX_ANSWER_CHARS = 64_000
# One search a node runs. A prompt never reaches a node whole: a longer one is
# condensed by the rewrite into at most MAX_SEARCH_QUERIES queries of this size,
# so a node's work per search has a ceiling however long the prompt is.
MAX_QUERY_CHARS = 1_000
MAX_SEARCH_QUERIES = 3
MAX_ENTITIES = 10
MAX_ENTITY_CHARS = 200
MAX_SOURCE_MENTIONS = 20
MAX_SOURCE_NAME_CHARS = 512
MAX_TOP_K = 50
MAX_RESULTS_PER_NODE = 50
MAX_CHUNK_CHARS = 20_000
MAX_SQL_CHARS = 8_000
MAX_NODES_PER_SESSION = 256
MAX_SOURCES_PER_ANSWER = 200
# Document names one node may list in ``sources`` mode.
MAX_SOURCES_PER_NODE = 2_000
MAX_SNIPPET_CHARS = 1_000
MAX_EVENT_CHARS = 4_000
MAX_AUDIO_BYTES = 25 * 1024 * 1024
# Base64 grows data by 4/3; the frame also carries a small JSON envelope.
MAX_FRAME_BYTES = MAX_AUDIO_BYTES * 4 // 3 + 64 * 1024
