# Contributing to TiDani

Thanks for helping. Bug reports, fixes, features and documentation are all welcome.

## Before you start

- For anything bigger than a small fix, open an issue first so we can agree on the approach.
- Read `CLAUDE.md` and the file for your area in `.claude/rules/`: they hold the conventions
  (naming, generated files, secrets, what not to log). They apply to people as much as to agents.

## Set up

See the README's "Build the parts" section. Each part builds and tests from its own folder; there is
no root build.

## Make a change

1. Branch from `main`.
2. Keep the change focused: one fix or feature per pull request.
3. Add or update tests for what you change.
4. Never hand-edit generated files (`cloud/packages/contracts/src/generated/*`, `brand/` outputs):
   change the source and regenerate.
5. Never commit secrets, `.env` files or real customer data. Only `.env.example` files are tracked.
6. Run the checks for the parts you touched before you push (the same ones CI runs):

   ```bash
   # node/
   cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && TIDANI_TEST_NO_KEYCHAIN=1 cargo test --workspace
   # cloud/ or client/
   pnpm install --frozen-lockfile && pnpm lint && pnpm typecheck && pnpm test
   # shared/
   uv sync --frozen --all-groups && uv run ruff check . && uv run mypy && uv run pytest
   # site/
   pnpm install --frozen-lockfile && pnpm build && pnpm check && pnpm check:site
   # brand/
   npm ci && npm run check
   ```

7. Open a pull request against `main` and fill in the template. CI runs on every pull request; the
   macOS and Windows builds of the node agent run when a maintainer adds the `ci:other-os` label.

## Commit messages

A short summary line in the imperative ("Fix the relay's log level"), a blank line, then what changed
and why. The product name is written **TiDani**.

## Licensing

By contributing you agree that your contribution is licensed under the
[Apache License 2.0](LICENSE), the same license as the project.
