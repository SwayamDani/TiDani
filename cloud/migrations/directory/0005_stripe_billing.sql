-- Beta: Stripe payments (test mode), beside a subscription and never in its way: a workspace
-- is made without paying (billing/confirm), and this only records what Stripe says about a
-- payment for it. One row per subscription, by our id. Stripe's customer and subscription ids
-- are not personal data, so they are kept plainly; no email, and never card data (Stripe holds
-- it). payment_state follows Stripe's webhooks; stripe_event_at is the newest event applied
-- (Stripe's `created`, ms), so an event delivered late never undoes a newer one.
CREATE TABLE stripe_billing (
  subscription_id        TEXT PRIMARY KEY,
  stripe_customer_id     TEXT,
  stripe_subscription_id TEXT UNIQUE,
  payment_state          TEXT NOT NULL DEFAULT 'none'
                         CHECK (payment_state IN ('none', 'incomplete', 'active', 'past_due', 'canceled')),
  paid_plan              TEXT CHECK (paid_plan IN ('starter', 'growth', 'enterprise')),
  current_period_end     INTEGER,
  stripe_event_at        INTEGER,
  updated_at             INTEGER NOT NULL
);
CREATE INDEX stripe_billing_customer ON stripe_billing (stripe_customer_id);

-- Every webhook event applied, by Stripe's event id: a redelivery is answered and not applied
-- twice. The id and when it came, nothing of the event itself.
CREATE TABLE stripe_events (
  id          TEXT PRIMARY KEY,
  received_at INTEGER NOT NULL
);
