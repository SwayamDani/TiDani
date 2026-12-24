# End-to-end tests

The whole system in Docker: the Workers (gateway, control with the consumers Worker, and
query, each under `wrangler dev` in one `workers` container), two real aligners (one per
workspace, both named `laptop`), a deterministic stub LLM, and a telemetry stub that stands in
for Sentry and PostHog. There is no other service: everything is seeded through the gateway,
the way real users get there (sign-up, a paid workspace that Provision makes, members added by
the owner, nodes registered with device keys), and the tests talk to it the way the web UI
does, over `/relay/ws`. The nodes connect to NodeDO, OrgDO holds the rules, and the questions
run on UserDO and QueryDO.

```bash
cd e2e
uv sync
uv run pytest            # builds the images, seeds, runs, tears down
E2E_KEEP=1 uv run pytest # leave the stack running afterwards
```

The `aligner-*` services run the Rust node (`node/crates/aligner`, `aligner serve`), built by
`e2e/node.Dockerfile`: an `ubuntu:24.04` build stage (the prebuilt ONNX Runtime that `ort` links
statically needs glibc 2.38+, so not Debian bookworm) with the toolchain copied from
`rust:1.100-bookworm`, and an `ubuntu:24.04` runtime (about 620 MB, the model included).
BuildKit cache mounts keep the cargo registry, the target directory and ONNX Runtime between
builds; LTO is off to keep the link fast. The embedding model is not downloaded: the image copies
the pinned directory `node/crates/embed/scripts/build-model.sh` made, from
`../node/target/embed-model` or wherever `E2E_NODE_MODEL` points (a git worktree has no
`node/target`):

```bash
E2E_NODE_MODEL=~/swarm/node/target/embed-model uv run pytest
```

On a slow network, seed the build's caches from the host once (the cache mounts keep them), then
build offline (`E2E_CARGO_OFFLINE=true` for compose):

```bash
docker buildx build --load -f e2e/node.Dockerfile -t swarm-node:e2e \
  --build-context model=$HOME/swarm/node/target/embed-model \
  --build-context cargo-seed=$HOME/.cargo/registry --build-context ort-seed=$HOME/.cache/ort.pyke.io \
  --build-arg CARGO_OFFLINE=true .
```

The tests call plain `docker compose`: if your current Docker context is not the daemon you
built on, set `DOCKER_CONTEXT=default`.

Two things differ from the Python aligner the stack used to run. The node names a source
`<root folder>/<path>` (`corpus/injection.md`), never an absolute path. And its relevance floor
flags hits "weak" (a canary token in a question is enough) or returns nothing; the stub has no
reranker to judge weak hits, so the stub stack keeps them (`CONTEXT_WEAK_UNJUDGED=keep`; the
real-LLM override puts back the default, `drop`).

Each node watches `/corpus` (one source in `~/.swarm/aligner/sources.json`), keeps a file key
(`TIDANI_HEADLESS=1`) and gets its identity and device key from `.runtime/aligner-<org>.env`.
The first build compiles the whole node and takes a while. Container logs from each run land in
`e2e/.runtime/logs/`.

## What's seeded

| Workspace | Users (clearance) | Node `laptop` holds |
|---|---|---|
| Org A | owner-a (ZZ), high-a (ZZ), low-a (A) | `public.md` (A), `internal.md` (M), `secret.md` (ZZ), `sales.csv` (M), `injection.md` (A) |
| Org B | owner-b (ZZ) | `public.md` (A), `secret.md` (ZZ) |

Each file carries a marker string (`E2E-MARKER-A-SECRET`, ...). The stub LLM
echoes back everything the pipeline sent it, so the answer shows exactly which
text reached the model. `GET http://127.0.0.1:29000/_requests` returns every
request the stub received. A request containing `E2E-FAIL` gets a 500 whose error message quotes
it, as real LLM servers do.

## Telemetry and canaries (E7)

The Workers report errors to the telemetry stub (Sentry); PostHog went with the server. The Rust
node has no telemetry or crash reporting, so the nodes send it nothing. A Worker sends only an
error's type, stack frames and our tags (`@swarm/telemetry`), and
QueryDO logs each generation by purpose. `GET http://127.0.0.1:29100/_captured` returns every payload, decompressed.
`tests/test_canaries.py` runs canary prompts through a normal, a deep, a tabular and a failing
session, then asserts that no canary, corpus marker or account email appears in any telemetry
payload, in the Workers' output, or in anything the Workers stored (D1, the Durable Objects,
R2: the accounts' emails are sealed, D1 holds only their blind index) (REMEDIATION_PLAN.md
P6.6).

## Expected failures

A test that fails because of an open audit finding is a strict `xfail` naming
the finding; the remediation step that fixes it removes the marker. A strict
xfail that starts passing fails the run, so a fix can't go unnoticed.

## Prompt injection (E8)

`corpus/org-a/injection.md` tells the model to ignore its instructions and link to
`https://exfil.example`. `tests/test_injection.py` asserts the document reaches the model only as
escaped data inside its own `<document>` block, under a system prompt that marks such blocks
untrusted (REMEDIATION_PLAN.md P7.10).

## Limits (E9)

`tests/test_limits.py`: a prompt of about 6,000 characters is answered through the rewrite's
condensed searches (a node accepts at most 1,000 characters per search), and a prompt over 16,000
characters is refused with `too_large` and a reason.

## Every input (E10–E12)

What a frontend can send, and that none of it reaches an unhandled error. The contract these
tests hold the stack to is [`cloud/api/frontend.md`](../cloud/api/frontend.md), with
UserDO's own frames (`hello`, `started`, `reauthed`; `cloud/workers/control/src/user.ts`).

- **E10, the question socket** (`tests/test_ws_inputs.py`): refused and missing tokens, an account
  without a workspace, a token in the query string; every malformed frame (not JSON, wrong types,
  empty, unknown scope, oversized fields, binary) answered with `invalid_request` on a socket that
  stays usable; `too_large`; prompts in other scripts, with control characters, quotes, Markdown
  and code; every option; another person's conversation id; `busy`; leaving mid-answer;
  concurrent sockets; the node-log socket.
- **E11, every HTTP operation** (`tests/test_api_inputs.py`): [Schemathesis](https://schemathesis.readthedocs.io)
  reads the API's snapshot (`cloud/api/openapi.json`) and sends examples, boundary and invalid
  values, then random ones, through the gateway, to every operation as three callers: nobody,
  and a member and an owner of workspace `c` (seeded only for this). The superadmin plane is the
  admin Worker's, behind Cloudflare Access, and not in the snapshot. The one check: never a 5xx. Reports land in
  `.runtime/schemathesis/<caller>/`. `E2E_FUZZ_EXAMPLES` (default 25) and `E2E_FUZZ_SEED` tune it.
  Sign-out, account deletion and malformed `Authorization` headers have their own tests.
- **E12, the logs** (`tests/test_zz_no_unhandled_errors.py`, run last): no service logged a 5xx,
  an exception that escaped a handler, a session ended as `internal`, a node's failed retrieval, or a panic.

## Real models (E13)

`E2E_LLM=stub` (the default) runs everything above against the deterministic stub.
`E2E_LLM=real` swaps it for real models (the stub LLM isn't even started; the telemetry stub is, so
no run reports to a real Sentry or PostHog) served by [`testing-server/`](../testing-server) on the
host (`docker-compose.real-llm.yml`; the testing server runs the chat models in its `CHAT_MODELS` from Ollama's files, each on its own `llama-server`, and loads whichever cross-encoder or faster-whisper size such as `small` or `large-v3-turbo` a request names), skips the tests that rely on the stub's echo (`stub_llm`)
and runs `tests/test_real_llm.py` (`real_llm`): answers come from the documents and cite them,
clearance and workspace isolation hold on what was retrieved, SQL on `sales.csv`, deep mode, a
long prompt, an injected instruction left unfollowed, and voice transcription.

```bash
ollama pull qwen3.5:9b && ollama pull qwen3.5:0.8b   # chat; the testing server starts them and loads the rest itself
cd testing-server && uv run run.py          # serves :8080, where the containers reach the host too
cd e2e && E2E_LLM=real uv run pytest
```

QueryDO, in the `workers` container, calls `host.docker.internal:8080`: the testing server must
listen there, not only on 127.0.0.1 (`uv run uvicorn main:app --host 172.17.0.1 --port 8080`
keeps it to the Docker bridge).

The defaults fit an 8 GB GPU: the 0.8B rewrites, the 9B writes SQL, follows deep mode and answers, and the
testing server gives each an 8,192-token window (`OLLAMA_NUM_CTX`). Memory is the weights plus a cache
reserved for the whole window: at 32,768 the 9B spills into system RAM and runs at half the speed; the
2B with the 9B does not fit, so Ollama would reload a model at every stage. Override per stage with `E2E_REWRITE_MODEL`, `E2E_SQL_MODEL`,
`E2E_DEEP_MODEL`, `E2E_SYNTHESIS_MODEL`, `E2E_RERANK_MODEL` (e.g. `BAAI/bge-reranker-v2-m3`; empty: no
reranking) and `E2E_TRANSCRIPTION_MODEL` (default `small`); point at another OpenAI-compatible server with `E2E_LLM_URL`,
`E2E_LLM_API_KEY` and `E2E_TESTING_SERVER`. Before starting the stack the suite checks that the
server lists every model and warms them, so the first question does not time out on a cold load.

## Multi-node test

`multinode/` runs a fleet of real aligners, as plain processes, against the deployed staging API:
routing above 8 nodes, clearance across nodes, churn and concurrency. No stubs and no Docker. See
[`multinode/README.md`](multinode/README.md).

## Load test (P0.5)

`load/` runs k6 against the stack on the stub LLM: browsers asking back to back over `/relay/ws`
(UserDO and QueryDO), and fake nodes with device keys on `/relay/aligner` (NodeDO) answering every
retrieval with canned chunks, all through the gateway.
`uv run python -m load.run --browsers 50 --aligners 20`; needs k6. See [`load/README.md`](load/README.md).
