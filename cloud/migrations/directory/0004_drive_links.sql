-- P7: which Swarm account a Google Drive account is linked to (the server's
-- gdrive_oauth_tokens.email, which it checked across accounts: one Google account, one
-- Swarm account). The Google address by its blind index (EMAIL_INDEX_KEY); the refresh token
-- itself is sealed in the account's AccountDO. One link per account.
CREATE TABLE drive_links (
  google_bidx TEXT PRIMARY KEY CHECK (length(google_bidx) = 64),
  user_id     TEXT NOT NULL UNIQUE,
  created_at  INTEGER NOT NULL
);
