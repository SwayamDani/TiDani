# TiDani (Swarm) monorepo

Federated AI workspace: each computer runs a node that indexes its own files; a Cloudflare control plane
routes questions to nodes and answers them with an LLM. Per-area rules live in `.claude/rules/` and load
when you touch matching files.

## Layout

- `node/` — Rust workspace: the node agent, the aligner binary (index, ingest, retrieve) and the relay to the cloud.
- `client/` — pnpm monorepo: React screens shared by the Electron desktop app and the web app.
- `cloud/` — pnpm monorepo: Cloudflare Workers, Durable Objects, D1 migrations, Terraform infra.
- `shared/` — Python `swarm_contracts`: wire schemas and the cross-language data files (clearance, file classes, vectors).
- `brand/` — design source of truth (`tokens.json`) and the generated CSS, logos, icons.
- `site/` — example.com marketing site (Astro, Cloudflare Worker).
- `e2e/` — Docker end-to-end stack, load tests, staging fleet tests.
- `testing-server/` — local OpenAI-compatible LLM server; staging's LLM through a Cloudflare Tunnel.
- `docs/` — RFCs (`rfc/`), plans (`plans/`), the node security model (`security.md`), manual test plans (`testing/`).

## Global conventions

- Work happens on `main`; branch from it and open a pull request back to it.
- Never read, print or commit `cloudflare.env` or any `.env` / `.env.*`. Only `.env.example` files are tracked.
- The product name is exactly **TiDani** (never Tidani / TIDANI). Domains (`example.com`) and internal `swarm-*` names stay lowercase.
- Python components use uv and extend the root `ruff.toml` (`extend = "../ruff.toml"`: py311, line length 120, ruff pinned `==0.17.0`).
- A broad `# noqa: BLE001|S110|S112` must carry a reason (`# noqa: BLE001 — <why>`); CI greps for bare ones in `shared/src`.
- Generated files are never hand-edited: change the source and regenerate (see each area's rules).
- When searching, exclude `.claude/worktrees/` — it holds full copies of the repo.

## Commands (what CI runs: `.github/workflows/checks.yml` and `heavy.yml`)

There is no root build; each component runs from its own directory.

```bash
# shared/
uv sync --frozen --all-groups && uv run ruff check . && uv run mypy && uv run pytest

# node/
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
TIDANI_TEST_NO_KEYCHAIN=1 cargo test --workspace
cargo clippy -p tidani-node-agent --all-targets -- -D warnings && cargo test -p tidani-node-agent   # also on windows + macos (NO_KEYCHAIN set on macos only)
bash crates/tokenizer/scripts/wasm-test.sh        # needs wasm-bindgen-cli 0.2.100 and Node 22

# client/
pnpm install --frozen-lockfile && pnpm lint && pnpm typecheck && pnpm test
(cd packages/ui && pnpm build-storybook)
(cd apps/web && pnpm build && pnpm exec playwright install --with-deps chromium && pnpm test:sizes)

# cloud/
pnpm install --frozen-lockfile && pnpm lint && pnpm typecheck && pnpm test
# cloud/infra (Terraform 1.13.4)
terraform fmt -recursive -check -diff
for env in dev staging prod; do terraform -chdir="envs/$env" init -backend=false -input=false -lockfile=readonly && terraform -chdir="envs/$env" validate; done
for m in cloudflare-env kms-root environment; do terraform -chdir="modules/$m" init -backend=false -input=false -lockfile=readonly && terraform -chdir="modules/$m" test; done

# brand/   (Node 20 in CI)
npm ci && npm run check

# site/    (needs full git history for sitemap lastmod)
pnpm install --frozen-lockfile && pnpm build && pnpm check && pnpm check:site

# shared/ dependency audit
uv export --frozen --no-dev --no-emit-project --no-emit-package swarm-contracts --format requirements-txt > /tmp/requirements.txt
uvx pip-audit==2.9.0 --requirement /tmp/requirements.txt --no-deps --disable-pip   # plus --ignore-vuln for each id in pip-audit-exceptions.txt
```

CI runs on GitHub's runners. `checks.yml` runs the no-compile checks on every pull request, for the parts it changed.
`heavy.yml` runs the compiling checks (Rust clippy, tests and wasm; client builds) on every pull request and push to
`main`; the node agent on macOS and Windows runs with a `ci:other-os` label, `gh workflow run heavy.yml --ref <branch>
-f other_os=true`, or a `v*` tag.

No CI covers the main `e2e/` stack, `testing-server/` or the installers. Nothing in CI deploys.

## Key docs

- `docs/rfc/0001-cloudflare-control-plane.md`
- `docs/rfc/0002-aligner-index-and-routing.md` — the Rust node's index and routing design
- `docs/security.md` — node security model; every claim names a proving test
- `cloud/api/openapi.json`, `cloud/api/frontend.md` — the HTTP contract the client uses

## Updating Rules
- When adding a new convention, put it in the matching `.claude/rules/<area>.md` file (or create one with `paths:` frontmatter) instead of root `CLAUDE.md`.
- Only add to root `CLAUDE.md` if the rule applies across the entire repo.