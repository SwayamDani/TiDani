# TiDani

A federated AI workspace. Each computer in a team runs a small node that indexes its own files and
keeps them there. A Cloudflare control plane routes each question to the computers likely to hold the
answer, gathers the matching passages, and answers with an LLM, citing the files it used. Files never
leave the computer they live on; only the passages a question needs are sent, and only to people
allowed to see them.

**Status:** working end to end and tested on a staging deployment. Contributions are welcome: open an
issue or a pull request (see [CONTRIBUTING.md](CONTRIBUTING.md)).

## How it works

```
 computer A            computer B                    Cloudflare
┌──────────────┐     ┌──────────────┐     ┌──────────────────────────────────────┐
│ node agent   │     │ node agent   │     │ gateway ─► control (auth, workspaces,│
│  └ aligner   │◄───►│  └ aligner   │◄───►│            access rules, routing)    │
│   index of   │ ws  │   index of   │ ws  │          ─► query (question pipeline)│──► LLM
│   its files  │     │   its files  │     │ D1 directory, Durable Objects, R2    │
└──────────────┘     └──────────────┘     └──────────────────────────────────────┘
                                                        ▲
                                         web app / desktop app (React, Electron)
```

- **Node** (`node/`, Rust): watches the folders you share, converts files (PDF, Office, spreadsheets,
  code, text), and builds a local hybrid index: keyword search plus int8 embeddings
  (bge-small-en-v1.5, run on the CPU with ONNX Runtime). Spreadsheets are also loaded into a local SQL
  store. It answers searches from the cloud over one outbound WebSocket and enforces access levels
  itself before anything leaves the machine.
- **Control plane** (`cloud/`, TypeScript on Cloudflare Workers): sign-up and sign-in, workspaces,
  members and teams, per-file access levels, billing (Stripe), and the router that learns which
  computers answer which kinds of question so it asks fewer of them over time. Workspace data is
  encrypted with keys wrapped by AWS KMS.
- **Question pipeline** (`cloud/workers/query`): classifies the question, searches the chosen
  computers in parallel, fuses and reranks the passages, runs SQL for spreadsheet questions, and
  streams an answer with citations from any OpenAI-compatible LLM.
- **Clients** (`client/`): one React codebase for the web app and the Electron desktop app.

The design is written up in [`docs/rfc/0001-cloudflare-control-plane.md`](docs/rfc/0001-cloudflare-control-plane.md)
(the control plane) and [`docs/rfc/0002-aligner-index-and-routing.md`](docs/rfc/0002-aligner-index-and-routing.md)
(the node's index and routing). The node's security model, with the test that proves each claim, is in
[`docs/security.md`](docs/security.md).

## Repository layout

| Folder | What |
|---|---|
| `node/` | Rust workspace: the node agent, the `aligner` binary (index, ingest, retrieve) and the relay to the cloud |
| `cloud/` | Cloudflare Workers, Durable Objects, D1 migrations, Terraform |
| `client/` | Web and desktop apps (React, Electron) |
| `shared/` | Wire schemas and data files shared across languages (Python, generates the TypeScript types) |
| `e2e/` | The whole system in Docker, plus load tests and fleet tests |
| `testing-server/` | A local OpenAI-compatible LLM server (llama.cpp) for development |
| `brand/`, `site/` | Design tokens and the marketing site |

## Try it locally (Docker, no accounts needed)

The quickest way to see it work: the e2e stack runs the Workers under `wrangler dev`, two real Rust
nodes and a stub LLM, seeds two workspaces through the public API, and runs the test suite against
them.

Needs Docker with BuildKit, [uv](https://docs.astral.sh/uv/), and the embedding model built once
(below).

```bash
# 1. Build the embedding model directory (once). Needs a Python with the export tools:
python3 -m venv /tmp/export && /tmp/export/bin/pip install -r node/crates/embed/scripts/export-requirements.txt
node/crates/embed/scripts/build-model.sh node/target/embed-model /tmp/export/bin/python

# 2. Run the stack and the tests
cd e2e
uv sync
E2E_KEEP=1 uv run pytest     # builds the images, seeds, runs the tests, leaves the stack up
```

The first build compiles the whole node and takes a while. With `E2E_KEEP=1` the stack stays up
afterwards; `e2e/README.md` lists the seeded workspaces, users and ports. To use a real model instead
of the stub, start `testing-server/` and run with `E2E_LLM=real` (see `e2e/README.md`).

## Build the parts

Each part builds from its own folder; these are the commands CI runs.

```bash
# Node (Rust stable)
cd node
cargo build --release            # target/release/aligner and target/release/tidani-node-agent
TIDANI_TEST_NO_KEYCHAIN=1 cargo test --workspace

# Cloud (Node 22+, pnpm 10)
cd cloud
pnpm install && pnpm lint && pnpm typecheck && pnpm test

# Clients
cd client
pnpm install && pnpm test
(cd apps/web && VITE_API_URL=http://localhost:5173/api pnpm dev)  # web app; proxies /api to the e2e stack on 127.0.0.1:28787
(cd apps/desktop && VITE_API_URL=https://api.<your domain> pnpm start) # desktop app

# Shared contracts (Python 3.11+)
cd shared
uv sync --all-groups && uv run pytest
```

## Deploy your own

A deployment is one Cloudflare account (Workers, D1, R2, Queues, a Tunnel) and one AWS account for
KMS, per environment. Replace the placeholder `example.com` hostnames with your own domain in
`cloud/infra/envs/<env>/main.tf`, the Workers' `wrangler.jsonc` files and `client/apps/*`.

1. **Infrastructure.** In `cloud/infra/envs/<env>`, copy `backend.hcl.example` and
   `terraform.tfvars.example` to their real names and fill them in, then with `CLOUDFLARE_API_TOKEN`
   and `AWS_PROFILE` set: `terraform init -backend-config=backend.hcl && terraform apply`. This makes
   D1, R2, the queues, the routes and the KMS keys. Put the KMS key ARNs and the D1 ids it prints into
   `cloud/workers/control/wrangler.jsonc`.
2. **Database:** `(cd cloud/workers/gateway && pnpm exec wrangler d1 migrations apply swarm-<env>-directory --env <env> --remote)`.
3. **Secrets**, on the control Worker with `pnpm exec wrangler secret put <NAME> --env <env>`:
   `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `EMAIL_INDEX_KEY`, `GOOGLE_CLIENT_ID`,
   `GOOGLE_CLIENT_SECRET`, and optionally `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`, `SENTRY_DSN`
   and `ALLOWED_EMAILS` (a closed-beta allowlist). The query Worker needs `LLM_API_KEY` (plus `LLM_ACCESS_CLIENT_ID` and `LLM_ACCESS_CLIENT_SECRET` if
   the LLM sits behind Cloudflare Access) and the
   consumers Worker `RESEND_API_KEY`; the gateway needs `TURNSTILE_SECRET`.
4. **Workers**, each with `pnpm exec wrangler deploy --env <env>` from its folder, in this order:
   control, then query and consumers, then gateway, then admin. On a brand-new environment deploy
   control once without its `QUERY` binding first, since control and query bind each other.
5. **LLM:** set the query Worker's `LLM_API_URL` (in its `wrangler.jsonc`) to any OpenAI-compatible endpoint (a hosted
   provider, or `testing-server/` behind a Cloudflare Tunnel).
6. **Web app:** `(cd client/apps/web && VITE_API_URL=https://api.<your domain> pnpm build)`, then
   deploy it with `wrangler deploy`.

`.claude/rules/cloud.md` has more detail on the deploy order and the side effects of each deploy.

## Use it

1. **Sign up** in the web or desktop app and create a workspace.
2. **Add a computer.** Build the node (above) and keep `aligner` next to `tidani-node-agent`. The
   desktop app registers the computer for you; on a server without the app, an admin makes an
   enrollment key in the app's Computers page, then:

   ```bash
   tidani-node-agent enroll --server-url https://api.<your domain> --key <enrollment key> --name my-server
   tidani-node-agent sources add ~/Documents
   tidani-node-agent install     # start at login; or `serve` to run it now
   tidani-node-agent status
   ```

3. **Share folders.** The node indexes what you add with `sources add` (or in the desktop app) and
   keeps the index up to date as files change. Nothing is uploaded.
4. **Invite people** and set access levels for people, teams and folders in the workspace settings.
5. **Ask.** Type a question in the app. The answer streams in with the files it came from; a person
   only ever gets passages from files their access level allows.

There is no packaged installer for the Rust node yet: build it from source.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). To report a security problem, see [SECURITY.md](SECURITY.md).

## License

[Apache License 2.0](LICENSE).
