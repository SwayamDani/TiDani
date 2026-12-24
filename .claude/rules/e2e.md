---
paths:
  - "e2e/**"
---

# e2e/ — end-to-end stack, load tests and fleet

Python/uv (`swarm-e2e`) plus Docker. The stack:
- the Workers (gateway, control, query) under `wrangler dev` in one container
- two aligners: the Rust node (`aligner serve`), built by `node.Dockerfile` on `ubuntu:24.04` (ort's ONNX Runtime needs glibc 2.38+). The model is copied from `E2E_NODE_MODEL` (default `../node/target/embed-model`; a worktree has none, so point it at the main checkout's). `E2E_CARGO_OFFLINE=true` builds offline once the cache mounts are seeded (README). The tests use the current Docker context: set `DOCKER_CONTEXT=default` if that is not the daemon.
- `stub-llm` and `stub-telemetry`

**No CI job runs this suite.** Run it locally before claiming end-to-end behaviour.

## Commands (from `e2e/`)

```bash
uv sync && uv run pytest                     # builds images, seeds, runs, tears down; E2E_KEEP=1 leaves it up
E2E_LLM=real uv run pytest                   # needs `cd testing-server && uv run run.py` on :8080
uv run python -m load.run --browsers 50 --aligners 20 --duration 120   # needs k6
```

Tuning env vars:
- `E2E_FUZZ_EXAMPLES` (default 25) and `E2E_FUZZ_SEED` tune the Schemathesis run.
- `E2E_*_MODEL`, `E2E_LLM_URL`, `E2E_LLM_API_KEY` and `E2E_TESTING_SERVER` override the LLM.

## Rules

- Seed everything through the gateway (sign-up, Provision, device keys). Tests talk to nodes over `/relay/ws`.
- A test failing on an open audit finding is a strict `xfail` naming the finding. Removing the marker is part of the fix.
- `test_zz_no_unhandled_errors.py` must stay last: it checks that no 5xx, escaped exception or traceback appeared.
- `test_canaries.py` asserts no canary, marker or account email reaches telemetry, Worker output, D1, DOs or R2. Don't weaken it.
- Markers: `e2e`, `stub_llm` (skipped with `E2E_LLM=real`), `real_llm`.
- With a real LLM, QueryDO reaches `host.docker.internal:8080`, so the testing server must bind where containers can reach it, not only 127.0.0.1. Default models fit an 8 GB GPU.
- Debug hooks:
  - Telemetry stub: `GET :29100/_captured`. Stub LLM: `:29000/_requests`.
  - `E2E-FAIL` in a request makes the stub return 500.
  - Corpus markers are `E2E-MARKER-*`.
  - Container logs land in `.runtime/logs/`.
- `corpus/`: `org-a` (A, M, ZZ) and `org-b`.

## Subdirectories

- `multinode/` — real node processes against deployed staging, no Docker: `python setup_fleet.py`. Needs `https://llm-staging.example.com/health`, about 10 GB of disk and about 900 MB of RAM per node.
- `router-lab/` — offline routing scoring on public LoTTE/BEIR only. Results go to `LAB_ROOT` (`~/swarm-router-lab`), never the repo. `replay.ts` runs the real `cloud/packages/router`.
