---
paths:
  - "cloud/**"
---

# cloud/ — Cloudflare control plane

pnpm workspace (`pnpm@10.34.7`, Node ≥22). Run from `cloud/`.

## Workers and packages

- `workers/gateway` — public edge: CORS, Turnstile, rate limits, speech-to-text; hands every request to control.
- `workers/control` — main Worker:
  - Durable Objects: `NodeDO`, `OrgDO`, `UserDO`, `AccountDO`, `PlatformDO`, `HandoffDO`, `RouterDO` (query binds `RouterDO` by `script_name`)
  - Workflows: Provision, DeleteAccount, DeleteWorkspace, Reconcile
  - D1 directory, auth, billing/Stripe, `AdminApi`
  - Crons `17 3 * * *` and `*/10 * * * *`
- `workers/query` — `QueryDO` (runs the question pipeline against the LLM) and `AdmissionDO`.
- `workers/consumers` — queue consumers for `query-events` and `email` (sent via Resend, with a DLQ).
- `workers/admin` — superadmin API behind Cloudflare Access (verifies `Cf-Access-Jwt-Assertion`; an empty `ACCESS_TEAM_DOMAIN`/`ACCESS_AUD` refuses everything); `workers_dev: false`.
- `packages/`:
  - `contracts` — zod generated from `shared/schema`, plus `clearance.ts`
  - `context` — the query pipeline
  - `crypto` — envelope encryption
  - `kms` — AWS KMS root
  - `policy` — access decisions
  - `router` — routing and beta sampling
  - `telemetry` — Sentry envelopes
  - `tokenizer` — the Rust tokenizer as wasm
  - `testing` — shared test fixtures
- `api/` — `openapi.json` and `frontend.md` (not a package).
- `migrations/directory/` — D1 SQL migrations.
- `infra/` — Terraform: modules `cloudflare-env`, `kms-root`, `environment`; `envs/{dev,staging,prod}`.

## Package boundaries

- Only `control` uses `kms`, `policy`, `router` and `tokenizer`.
- `query` has **no KMS credential and no `OrgDO` binding** (RFC Q4). Keep it that way.
- `admin` depends only on `telemetry` and `jose`.

## Commands

```bash
pnpm types                         # first: worker-configuration.d.ts is gitignored; lint/typecheck run it too
pnpm lint && pnpm typecheck && pnpm test   # worker tests run in workerd (@cloudflare/vitest-plugin)
(cd workers/<w> && pnpm dev)       # wrangler dev
(cd packages/contracts && pnpm generate [--check])
node scripts/stripe-test-setup.mjs [--webhook <url> --out <file>]   # refuses non sk_test_ keys
```

**Deploy** (manual; `ENV` is dev, staging or prod; workers are named `swarm-<env>-<worker>`). Order:

1. D1 migrations: `(cd workers/gateway && pnpm exec wrangler d1 migrations apply "swarm-$ENV-directory" --env "$ENV" --remote)`.
2. Control. On a brand-new environment deploy it once without its `QUERY` binding, since control and query bind each other's classes.
3. Query and consumers.
4. Gateway, then set `gateway_deployed = true` in Terraform.
5. Admin, then set `admin_deployed = true`.

Each deploy is `pnpm exec wrangler deploy --env "$ENV"`; set secrets with `pnpm exec wrangler secret put <NAME> --env "$ENV"`.

**Deploy side effects:**
- A control deploy restarts every `UserDO`: browser sockets drop and reconnect.
- A query deploy ends in-flight questions.

**Terraform** (`cd infra/envs/<env>`):
- Copy `backend.hcl.example` and `terraform.tfvars.example` to their real names.
- Run `terraform init -backend-config=backend.hcl`, then `plan` and `apply`.
- Env vars: `CLOUDFLARE_API_TOKEN`, `AWS_PROFILE`.
- Each environment has its own Cloudflare account and AWS KMS account.
- Terraform owns D1, R2 (the audit bucket is locked for 7 years), queues, the Tunnel and routes. Wrangler owns Workers, DOs and Workflows.
- The staging `backend.hcl` and `terraform.tfvars` are real files; never commit them.

## Rules

- Secrets only through `wrangler secret put`, never in `vars`:
  - AWS keys, `EMAIL_INDEX_KEY`, the Google client
  - `RESEND_API_KEY`, `TURNSTILE_SECRET`, the Stripe keys
  - `LLM_API_KEY`, the Access service tokens
  - `SENTRY_DSN`, `ALLOWED_EMAILS`
- `MASTER_KEY` is for dev and the e2e stack only; never deploy it.
- `ALLOWED_EMAILS` (the closed-beta gate) is personal data: keep it out of the repo and logs.
- `BILLING_OPEN` is `"true"` only on staging (Stripe in test mode); dev and prod stay `"false"`. Stripe keys are test mode only.
- Never log content (questions, answers, file text, emails). `@swarm/telemetry` sends only error type, stack frames and allowlisted tags, never the message; no `SENTRY_DSN` means nothing is sent.
- A route change updates `api/openapi.json` and `api/frontend.md` together. `control/test/routes.test.ts` and the gateway's `test/conformance.test.ts` check it.
- Never hand-edit `packages/contracts/src/generated/*`. The Python models in `shared/` are the source of truth; run `pnpm generate`.
- Compare clearance only through `clearanceScore` / `parseClearance` from `@swarm/contracts`.
- Audit events to alert on:
  - `kms_decrypt_refused`, `kms_decrypt_unexpected_principal` (from the 10-minute CloudTrail check in `kms-audit.ts`)
  - `audit_archive_broken`, `audit_chain_broken`, `audit_archive_conflict`
- Staging and prod share domains. The staging API is `https://api-staging.example.com`.
