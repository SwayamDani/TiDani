-- P7.1: the rest of the directory (RFC 0001 §5.2). What the gateway and the control Worker
-- need to name an object before they know anything else, and nothing more: no email, no
-- name, no credential (those are AccountDO's, in the person's jurisdiction).
--
-- account_index: one row per account. email_bidx is HMAC-SHA256(EMAIL_INDEX_KEY, the
-- normalised email), hex; its primary key is "one email, one account" (§7.1). org_id is
-- the authority for "one org per person": joining one is a compare-and-set
-- `UPDATE … SET org_id = ? WHERE user_id = ? AND org_id IS NULL` (§7.3). A purged account's
-- row is deleted, so the email can be registered again, as Postgres allows.
CREATE TABLE account_index (
  email_bidx   TEXT PRIMARY KEY CHECK (length(email_bidx) = 64),
  user_id      TEXT NOT NULL UNIQUE,
  jurisdiction TEXT NOT NULL DEFAULT 'default' CHECK (jurisdiction IN ('default', 'eu', 'fedramp')),
  org_id       TEXT,
  status       TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'deleted_grace')),
  created_at   INTEGER NOT NULL
);
CREATE INDEX account_index_org ON account_index (org_id) WHERE org_id IS NOT NULL;

-- org_index gains its owner (one org per owner), jurisdiction, status and plan. An org that
-- reached the directory by MigrateOrg (P4) before these columns existed has no owner here:
-- NULL, which the unique index ignores.
ALTER TABLE org_index ADD COLUMN owner_user_id TEXT;
ALTER TABLE org_index ADD COLUMN jurisdiction TEXT NOT NULL DEFAULT 'default' CHECK (jurisdiction IN ('default', 'eu', 'fedramp'));
ALTER TABLE org_index ADD COLUMN status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'suspended'));
ALTER TABLE org_index ADD COLUMN plan TEXT;
CREATE UNIQUE INDEX org_index_owner ON org_index (owner_user_id) WHERE owner_user_id IS NOT NULL;

-- The platform scope's KEKs (implementation plan §9, from key_encryption_keys' platform rows),
-- wrapped by the root (KMS) under {scope: "platform", kek_version}. Every isolate of control
-- unwraps the active one at most once an hour; accounts' DEKs (in each AccountDO) and the
-- auth signing keys' DEK (in PlatformDO) are wrapped by it.
CREATE TABLE platform_keys (
  version    INTEGER PRIMARY KEY CHECK (version > 0),
  wrapped    TEXT NOT NULL,
  state      TEXT NOT NULL CHECK (state IN ('active', 'retired')),
  created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX platform_keys_one_active ON platform_keys (state) WHERE state = 'active';
