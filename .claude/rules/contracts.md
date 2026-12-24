---
paths:
  - "shared/**"
  - "cloud/packages/contracts/**"
  - "client/packages/api/src/clearance.ts"
  - "node/crates/relay/src/clearance.rs"
---

# Cross-language contracts and clearance

`shared/` (`swarm_contracts`, Python 3.11, uv, `mypy --strict`) is the source of truth for wire types and the shared data files. Consumers:
- the Rust node (relay tests, `include_str!` of `file_classes.json`)
- `cloud/packages/contracts` (generated zod)
- `client/packages/api`
- `e2e/`

## Clearance levels

- Levels run A … Z, AA … ZZ, scored `tier*27 + sub`: A=0, Z=675, ZA=676, ZZ=701. **Ordering is by score, never by string**: `AC` (3) < `B` (27).
- The parser is strict: ASCII only, no empty string, case and whitespace normalised first. A malformed level fails closed.
- Four implementations must agree. Each is pinned to `shared/src/swarm_contracts/data/clearance_vectors.json` by a test:

  | Implementation | Pin test |
  |---|---|
  | `shared/src/swarm_contracts/clearance.py` | `shared/tests/test_clearance.py` |
  | `cloud/packages/contracts/src/clearance.ts` | `cloud/packages/contracts/test/clearance.test.ts` |
  | `client/packages/api/src/clearance.ts` | `client/packages/api/test/clearance.test.ts` |
  | `node/crates/relay/src/clearance.rs` | `scores_match_the_shared_vectors`, `normalises_and_rejects_as_the_strict_parser_does` |

  A change to the rule changes the vectors file and all of them together.

## Data files and schemas

- `src/swarm_contracts/data/clearance_vectors.json`, `file_classes.json` and `data/vectors/*.json` (frames, grants, node_connect, routing, …) are the shared fixtures. Load them via `data.py` (`importlib.resources`), never by repo-relative path.
- `data/vectors/routing.json` is written by `shared/scripts/gen_routing_vectors.py`. It is independent of `swarm_contracts.routing` on purpose, as a cross-check.
- After changing a model, run `uv run python -m swarm_contracts.schema` to regenerate `shared/schema/*.json` (`test_schema_snapshot.py` fails otherwise). Then run `pnpm generate` in `cloud/packages/contracts`. Commit both outputs.
- Commands (from `shared/`): `uv sync --frozen --all-groups && uv run ruff check . && uv run mypy && uv run pytest`.
