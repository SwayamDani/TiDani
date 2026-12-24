-- The directory (RFC 0001 §5.2), global and free of plaintext PII. P3 needs only the per-org
-- cutover flags; P7 adds the columns the RFC lists (owner, jurisdiction, status, plan).
--
-- flags is a JSON object. "nodes": "nodedo" sends the org's device-key nodes to NodeDO
-- (implementation plan P3); absent, or anything else, leaves them on the Python server.
-- Rollback is setting it back, never a deploy.
CREATE TABLE org_index (
  org_id TEXT PRIMARY KEY,
  flags  TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(flags) AND json_type(flags) = 'object')
);
