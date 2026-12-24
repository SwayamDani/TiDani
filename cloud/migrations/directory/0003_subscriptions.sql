-- P7.4: subscriptions stay cross-tenant, in the directory (implementation plan §9): billing
-- reads them by account, and the Provision Workflow is their only writer besides the billing
-- routes. The server's columns, by account id; no email.
CREATE TABLE subscriptions (
  id                TEXT PRIMARY KEY,
  user_id           TEXT NOT NULL,
  plan              TEXT NOT NULL CHECK (plan IN ('starter', 'growth', 'enterprise')),
  plan_type         TEXT NOT NULL DEFAULT 'cloud' CHECK (plan_type IN ('cloud')),
  status            TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'active', 'cancelled')),
  payment_provider  TEXT,
  payment_reference TEXT,
  created_at        INTEGER NOT NULL,
  activated_at      INTEGER
);
CREATE INDEX subscriptions_user ON subscriptions (user_id, created_at);
