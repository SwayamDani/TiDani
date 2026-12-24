# Infrastructure (RFC 0001 plan, P0.6)

Terraform for the three environments. Each has its own Cloudflare account and
its own AWS account for the KMS root.

```text
modules/
  cloudflare-env/   D1 directory, R2 buckets per jurisdiction, queues + DLQs, GPU-pool tunnel, gateway route
  kms-root/         multi-region KMS key + replica, key policy, control's IAM user
  environment/      both of the above for one environment
envs/{dev,staging,prod}/
```

Workers, Durable Objects and Workflows are **not** here: wrangler deploys them
and binds to these resources by name (`terraform output cloudflare`). How, in
order, is under "Deploying the Workers".

## Applying an environment

```bash
cd cloud/infra/envs/staging
cp backend.hcl.example backend.hcl          # fill in; the state bucket is made by hand
cp terraform.tfvars.example terraform.tfvars
export CLOUDFLARE_API_TOKEN=...             # scoped to this environment's account
export AWS_PROFILE=swarm-staging-kms        # the AWS account that holds this environment's key
terraform init -backend-config=backend.hcl
terraform plan
terraform apply
```

The zone must already be in the Cloudflare account. Set `gateway_deployed = true`
only after the first `wrangler deploy` of `swarm-<env>-gateway`: a route must
name a script that exists.

## Deploying the Workers

Five Workers, each with `env.{dev,staging,prod}` in its `wrangler.jsonc`, named as
Terraform names them (`terraform output cloudflare` → `control_script`,
`gateway_script`, `query_script`, `consumers_script`, `admin_script`). There is no other
service: the gateway hands every request to control.

| Worker | Script | Binds to |
|---|---|---|
| `workers/control` | `swarm-<env>-control` | its own Durable Objects (`NodeDO`, `OrgDO`, `UserDO`, `AccountDO`, `PlatformDO`, `HandoffDO`), `QueryDO` in the query script, the `Provision`, `DeleteAccount`, `DeleteWorkspace` and `Reconcile` workflows (the last nightly, a cron), `DIRECTORY` (D1), the audit and query-events buckets, the `query-events` and `email` queues (producer); the `AdminApi` entrypoint for the admin Worker |
| `workers/query` | `swarm-<env>-query` | its own `QueryDO`, which runs the pipeline (P6.1); `UserDO` and `NodeDO` in the control script; calls the GPU pool's OpenAI-compatible server behind the Tunnel (`LLM_API_URL`, a model per stage, `LLM_API_KEY` and the Access service token as secrets). No KMS credential, no `OrgDO` (RFC Q4) |
| `workers/consumers` | `swarm-<env>-consumers` | the `query-events` queue (consumer, with its dead-letter queue), the default jurisdiction's `query-events` bucket, `OrgDO` in the control script; the `email` queue (consumer, with its dead-letter queue), sent through Resend (`RESEND_API_KEY`) |
| `workers/admin` | `swarm-<env>-admin` | `CONTROL` (control's `AdminApi` entrypoint); the admin route, behind the Access application (`admin_hostname`, `admin_emails`, `admin_deployed`); `ACCESS_TEAM_DOMAIN` and `ACCESS_AUD` (`terraform output` → `cloudflare.admin_access_aud`) |
| `workers/gateway` | `swarm-<env>-gateway` | `CONTROL` (the control Worker), `DIRECTORY` (D1), the rate-limit binding; the route above; `STT_URL` (the GPU pool's speech-to-text, behind the Tunnel) |

Before an environment's first deploy, replace its placeholders: both D1 `database_id`s (all
zeros, in control's and the gateway's files) with `terraform output` →
`cloudflare.d1_directory_id`; control's `KMS_KEY_ARNS` (empty) with `terraform output -raw
kms_key_arns`; and control's `PUBLIC_BASE_URL` and `WEB_BASE_URL` (`https://api.<env>.invalid`,
`https://app.<env>.invalid`) with the API's and the web UI's origins. The placeholders fail
rather than reach anything. Then, from `cloud/`:

```bash
ENV=staging
# 1. The directory's schema (cloud/migrations/directory), before anything reads it.
(cd workers/gateway && pnpm exec wrangler d1 migrations apply "swarm-$ENV-directory" --env "$ENV" --remote)

# 2. control first: the gateway's and the admin Worker's service bindings must name a script
#    that exists. The AWS key pair is the one "The KMS root" below makes; EMAIL_INDEX_KEY is 32
#    random bytes in hex (`openssl rand -hex 32`), set once: changing it orphans every account.
#    Google sign-in is offered only with both its client id and secret.
(cd workers/control && pnpm exec wrangler secret put AWS_ACCESS_KEY_ID --env "$ENV")
(cd workers/control && pnpm exec wrangler secret put AWS_SECRET_ACCESS_KEY --env "$ENV")
(cd workers/control && pnpm exec wrangler secret put EMAIL_INDEX_KEY --env "$ENV")
(cd workers/control && pnpm exec wrangler secret put GOOGLE_CLIENT_ID --env "$ENV")
(cd workers/control && pnpm exec wrangler secret put GOOGLE_CLIENT_SECRET --env "$ENV")
#    The closed beta: ALLOWED_EMAILS lists who may have or use an account, as exact addresses
#    or `@domain.tld` for a whole domain, separated by commas, spaces or newlines, any case
#    (e.g. `a@example.com, @team.example`). Everyone else is refused 403 `beta_closed` on
#    register, login, checkout, refresh, invite accept, set-password and Google sign-in.
#    Unset or empty, the gate is off. It is personal data: keep it out of the repo and logs.
#    Removing someone ends their session within the access token's 10 minutes. To open the
#    beta: `wrangler secret delete ALLOWED_EMAILS --env "$ENV"`.
(cd workers/control && pnpm exec wrangler secret put ALLOWED_EMAILS --env "$ENV")
(cd workers/control && pnpm exec wrangler deploy --env "$ENV")

# 3. query and consumers, which bind control's classes by script name (and control binds
#    QueryDO back). query's LLM_API_URL is the GPU pool's hostname on the Tunnel, ending /v1,
#    and LLM_<STAGE>_MODEL names each stage's model (wrangler.jsonc); LLM_API_KEY is the
#    pool's key and LLM_ACCESS_CLIENT_ID/SECRET the Access service token in front of it.
#    LLM_RERANK_MODEL names the pool's cross-encoder: the context engine's default
#    (CONTEXT_STAGES=cover,compress, P6.5) was chosen with a reranker, so leave it empty only
#    knowingly.
#    On an environment's very first deploy the two refuse each other: each binds a class the
#    other must already export, in either order. Deploy control once from a copy of its
#    wrangler.jsonc without that environment's QUERY binding, then query, then control as it
#    stands. Later deploys need no order.
(cd workers/query && pnpm exec wrangler secret put LLM_API_KEY --env "$ENV")
(cd workers/query && pnpm exec wrangler secret put LLM_ACCESS_CLIENT_ID --env "$ENV")
(cd workers/query && pnpm exec wrangler secret put LLM_ACCESS_CLIENT_SECRET --env "$ENV")
(cd workers/query && pnpm exec wrangler deploy --env "$ENV")
(cd workers/consumers && pnpm exec wrangler secret put RESEND_API_KEY --env "$ENV")
(cd workers/consumers && pnpm exec wrangler deploy --env "$ENV")

# 4. The gateway, then gateway_deployed = true here for its route. With STT_URL set (P5.4),
#    STT_API_KEY and the Access service token are its secrets.
(cd workers/gateway && pnpm exec wrangler deploy --env "$ENV")

# 5. The admin plane (P7): after control, whose AdminApi it binds; then admin_deployed = true.
(cd workers/admin && pnpm exec wrangler deploy --env "$ENV")
```

Each Worker reports errors to Sentry with a `SENTRY_DSN` secret (`wrangler secret put SENTRY_DSN --env "$ENV"`
in each); without one nothing is sent. Only an error's type, stack frames and our tags go, never its
message (`packages/telemetry`).

`wrangler deploy` warns that the AWS key pair, `EMAIL_INDEX_KEY`, Google's
client, `MASTER_KEY`, `RESEND_API_KEY` and `TURNSTILE_SECRET` are not in `env.<env>.vars`:
they are secrets, set with `wrangler secret put`, never vars. `MASTER_KEY` is for development
and the e2e stack only; never set it in a deployed environment.

A deploy of `control` restarts every UserDO, so browser sockets drop; the clients reconnect
and resume their question by `sid` from QueryDO, which runs in the query script and is not
restarted. A deploy of `query` ends the questions in flight (each tells its browser).

The audit archive (`workers/control/src/audit.ts`): from its creation, each org's OrgDO writes
its hash-chained audit log to the default jurisdiction's audit bucket
(`swarm-$ENV-audit-default`, write-once for `audit_lock_days`) every hour, as
`chain/<org id>/<first seq>.json`, and drops rows older than 90 days once the bucket has
them. A verifier recomputes the bucket's chain once a day. Alert on the log events
`audit_archive_broken`, `audit_chain_broken` and `audit_archive_conflict`: after one, nothing
moves past the break until someone has looked, and `OrgDO.archiveStats()` reports where it
stopped (`brokenAt`).

## The KMS root (finishes P1's exit checklist)

`kms-root` creates the key, its replica, and the key policy: control may `Encrypt` and
`Decrypt` only with the `{scope, kek_version, org_id}` context
(`cloud/packages/kms/src/root.ts`), and nobody may for an `org:` scope without `org_id`. It
also creates the IAM user `swarm-control-<env>`, allowed to use the key and to read CloudTrail's
KMS events, for control's check (below).

After `apply`:

1. `aws iam create-access-key --user-name swarm-control-<env>`, and set the pair as control's
   `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` (step 2 above). Terraform does not make
   it, so the secret never lands in state.
2. `terraform output -raw kms_key_arns` is control's `KMS_KEY_ARNS`, and `terraform output kms`'s
   `control_user_arn` its `KMS_PRINCIPAL_ARN`.

Every 10 minutes control reads the key's `Decrypt` events from CloudTrail
(`workers/control/src/kms-audit.ts`) and alerts through Sentry on one KMS refused
(`kms_decrypt_refused`) or one by any principal but `KMS_PRINCIPAL_ARN`
(`kms_decrypt_unexpected_principal`). Keep each environment's key in its own AWS account.

A deployed environment starts on KMS: nothing there was ever sealed under `MASTER_KEY`, so
there is no root to move.

## Stripe (beta, TEST MODE only)

Paying is optional: workspaces are made by `POST /billing/subscribe` + `/billing/confirm`
without it, and without the config below the payment routes (`/billing/stripe/*`) answer 409
`Payments are not set up yet.` (the webhook a bare 400) and nothing else changes. Control talks to Stripe's REST API
itself (`workers/control/src/stripe.ts`, API version `STRIPE_API_VERSION`); what Stripe says
comes back by webhook into the directory's `stripe_billing` (migration `0005`), by our
subscription id. Stripe holds the card; the directory holds Stripe's customer and subscription
ids and the payment's state, never an email.

**Billing is shut in the beta.** The var `BILLING_OPEN` (in every environment of `workers/control/wrangler.jsonc`)
is `"false"`: whatever else is configured, the payment routes answer 409 `Billing is closed while TiDani is in
beta.` (the webhook 400), `GET /billing/status` says `payment.configured: false`, and the app tells admins
there is no billing for now. Set it to `"true"` and deploy to open payments (test mode only for now).

Live mode is out of scope: control refuses any `STRIPE_SECRET_KEY` that is not `sk_test_…`
(logging `stripe_key_refused`, never the key) and ignores live-mode events, and the script
below refuses one too. The prices, per workspace per month in USD: Starter $20, Growth $50;
Enterprise is "contact us" and has no price (checkout and `POST /billing/change-plan` answer
409 `contact_sales` for it). What each plan allows (people, computers, computers per person, servers) is
`workers/control/src/accounts/plan-limits.ts`, enforced by control.

```sh
cd cloud
ENV=staging
# 1. Products and monthly prices (idempotent: found again by lookup_key), and the billing
#    portal's settings (card updates, invoices, cancel at the period's end, no plan switching).
#    If it says the portal is NOT SET: Stripe dashboard, test mode, Settings > Billing >
#    Customer portal, press Save once, and run it again. It prints the two price ids, never the key.
#    A price whose amount changed (Stripe's are immutable) is made anew, takes the lookup_key
#    over, and the old one is archived (it says which); Enterprise's old price is archived too.
read -rs STRIPE_SECRET_KEY && export STRIPE_SECRET_KEY      # paste sk_test_…, not echoed
node scripts/stripe-test-setup.mjs
# 2. Put the printed ids in workers/control/wrangler.jsonc, env.$ENV.vars:
#    STRIPE_PRICE_STARTER, STRIPE_PRICE_GROWTH (Enterprise has none).
# 3. The webhook endpoint for the events control handles; its signing secret goes only to the
#    file (mode 0600, never printed; --replace makes a new endpoint if one exists for the URL).
node scripts/stripe-test-setup.mjs --webhook https://api-staging.example.com/billing/stripe/webhook --out /tmp/whsec-$ENV
# 4. The two secrets, then deploy (the migration first: step 1 of "Deploying the Workers").
printf %s "$STRIPE_SECRET_KEY" | (cd workers/control && pnpm exec wrangler secret put STRIPE_SECRET_KEY --env "$ENV")
(cd workers/control && pnpm exec wrangler secret put STRIPE_WEBHOOK_SECRET --env "$ENV") < /tmp/whsec-$ENV
shred -u /tmp/whsec-$ENV; unset STRIPE_SECRET_KEY
(cd workers/control && pnpm exec wrangler deploy --env "$ENV")
```

`GET /billing/status`'s `payment.configured` is true once the key, the webhook secret and both
prices are set.

Enterprise is set by us, by hand: there is no call for it (the superadmin plane only reads
plans). Once it is agreed, on the workspace's owner (their `user_id` from the superadmin
plane's workspace view):

```sh
(cd workers/control && pnpm exec wrangler d1 execute "swarm-$ENV-directory" --remote --env "$ENV" --command \
  "UPDATE subscriptions SET plan = 'enterprise' WHERE user_id = '<owner user_id>' AND status = 'active'; UPDATE org_index SET plan = 'enterprise' WHERE owner_user_id = '<owner user_id>'")
```

Its limits lift at once (Enterprise has none). The owner can later move it back to Starter or
Growth themselves, if the workspace is within that plan's limits. The webhook is `https://api-staging.example.com/billing/stripe/webhook`
(the gateway passes it to control untouched: no token, the raw body and `Stripe-Signature`).
Test with Stripe's test cards, any future expiry and CVC: `4242 4242 4242 4242` (paid),
`4000 0025 0000 3155` (asks for 3-D Secure), `4000 0000 0000 0341` (the card attaches but
its charges fail; with a test clock it makes a renewal fail: `past_due`), `4000 0000 0000 9995` (declined). `stripe trigger` (Stripe CLI)
or the dashboard's "Send test event" exercise the webhook. Log events to watch:
`billing_payment_state_changed`, `billing_stripe_webhook_refused` (a bad signature),
`billing_stripe_event_unmatched`, `stripe_api_error` (type and code only).

## Checks

CI runs `terraform fmt -check` and `terraform validate` on each environment
(`infra-checks`), without credentials. Nothing is planned or applied from CI.

`terraform test` applies each module against mocked providers (`modules/*/tests/`):
the buckets per jurisdiction, the audit buckets' seven-year lock and nothing else locked,
the 400-day expiry on raw query events, the queues and their dead-letter queues, the route
and the widget only when asked for, the key root's policy, and, for dev, staging and prod,
that the script, bucket and database names are the ones `wrangler.jsonc` binds to. Locally,
without installing Terraform:

```bash
cd cloud/infra/modules/environment   # or cloudflare-env, kms-root
docker run --rm -u "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD/../../..:/w" -w /w/infra/modules/environment \
  hashicorp/terraform:1.13.4 init -backend=false && \
docker run --rm -u "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD/../../..:/w" -w /w/infra/modules/environment \
  hashicorp/terraform:1.13.4 test
```

A mocked apply checks what Terraform would ask for, not what Cloudflare and AWS would do with
it: that the bucket lock refuses an overwrite, or that the key policy refuses an org scope
without its org id, is for the first apply in staging to show.
