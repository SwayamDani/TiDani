---
paths:
  - "node/**"
---

# node/ — Rust workspace (the node)

Replaced the legacy Python aligner, now deleted (RFC 0002 §14). All crates under `crates/` are workspace members.

## Crates

- `agent` (bin `tidani-node-agent`) — keeps this computer's aligner running with or without the app; loopback API, writes `~/.swarm/agent/agent.json`; `serve`, `install`/`uninstall` (`--system` for headless), `enroll`, `sources`, `status`.
- `aligner` (bin `aligner`) — the node binary wiring the crates: `serve`, `convert-worker`, `secrets-protocol`, `access-log`, `search`, `status`.
- `index` — one SQLite/SQLCipher DB (ledger, chunks, FTS5, routing tables) + encrypted vector files.
- `ingest` — document model, structure-first chunker, admission control, passage selection.
- `convert` — file converters, run in an isolated `convert-worker` child with a heap cap and timeout.
- `code` (`swarm-code`) — tree-sitter symbols and code chunking (16 `lang-*` features).
- `tabular` — spreadsheets/delimited files into DuckDB, schema cards, read-only SQL validation.
- `embed` — ONNX Runtime embeddings, tokenizer, pooling, quantisation (`embed-tool`).
- `retrieve` — keyword, dense and exact lanes, fusion, relevance floor (`no_match`), probe mode.
- `relay` — WebSocket to the cloud, grant verification, classification sync, routing frames, clearance, egress profile.
- `gdrive` — Drive files synced through the cloud; the node never holds Google tokens.
- `governor` — bounded background queue, thread budgets, priority, throttling.
- `secrets` — at-rest key: derivation, OS keystore, stdin handoff, 0600/0700 perms, `harden`.
- `tokenizer` (`swarm-tokenizer`) — shared versioned tokenizer, keyed term hashing, Bloom; also builds to wasm.

## Commands (from `node/`)

```bash
cargo fmt --check                                     # rustfmt.toml: width 120
cargo clippy --workspace --all-targets -- -D warnings
TIDANI_TEST_NO_KEYCHAIN=1 cargo test --workspace      # needs network: embed downloads ONNX Runtime
cargo test -j 2 -p <crate>                            # on this machine prefer one crate at a time
bash crates/tokenizer/scripts/wasm-test.sh            # wasm-bindgen-cli must be exactly 0.2.100 (= crate pin)
EMBED_MODEL_DIR=<dir> cargo test -p embed --test real_model   # model tests skip without EMBED_MODEL_DIR / SWARM_MODEL_DIR
INDEX_TEST_KEY=1 cargo test -p index                  # index suites against keyed (encrypted) indexes
```

- `TIDANI_TEST_NO_KEYCHAIN=1` stops tests waiting on the OS keychain.
- The dev profile keeps `debug = "line-tables-only"` (deps `false`): full debug info made a 1.4 GB binary and ran this 14 GB machine out of memory. Don't raise it.
- The agent CI job also runs on Windows and macOS; the workspace job is Linux only.

## Code rules

- Workspace lints: `unsafe_code = "deny"` (opt out per site with `#[allow(unsafe_code)]` only where needed), `missing_docs` warn, clippy `unwrap_used`/`expect_used`/`panic` warn; CI makes warnings errors. Tests may `#![allow(...)]` these.
- `index` and `agent` don't set `[lints] workspace = true`, so the workspace lints don't reach them yet — don't assume they do.
- Errors are `thiserror` types. Refusals carry fixed reason codes, never error text. Store errors never contain the key.
- Logging goes through `nodelog::event(level, "<fixed &'static str>", &[fields])`, each field marked `local` or `stream`. Paths, SQL, query text and error text are `local` and never enter the streamed `LogBuffer` (`aligner/tests/private_logs.rs`). The relay's `tracing` is routed into `nodelog`.

## Security invariants

- Clearance filtering happens **inside every index query** (BM25, bit scan, exact lane, coverage, `read_chunk`) — never after retrieval. `max_level` comes from the verified grant, never the request body. The relay drops anything above the grant a second time.
- File-name mentions resolve only among files at or below the grant's level (no existence oracle).
- Fail closed:
  - Default level is `ZZ` until the first classification sync.
  - Uncovered Drive files take `DRIVE_UNCLASSIFIED_LEVEL`.
  - Grants are refused until the server sent the node's floor.
  - A broken `egress.json` turns all owner switches off.
  - No keystore means refuse to start, unless `TIDANI_HEADLESS=1` asks for a file key.
- Local API: 127.0.0.1 only, `X-Admin-Token` required, only `/health` open. The agent refuses requests carrying an `Origin` header.
- Paths: locally keys are absolute. Anything off-device is `<root folder name>/<path under root>`, `~` for a root at or above home (`aligner/src/paths.rs::wire_source`). Never send an absolute path or the home directory name off the computer.
- `node/egress-manifest.json` lists every unasked off-device frame and HTTP call. Tests in `relay`, `aligner` and `gdrive` fail on any unlisted frame tag or HTTP caller — add new egress to the manifest, with its owner switch.
- No telemetry, crash reporting or external LLM/network calls from the node; the embed model is read from disk only.
- The storage key never leaves the computer. Stores are encrypted; home 0700, files 0600, umask 077.
- Line ranges set chunk levels only when offsets are the file's own bytes; otherwise the chunk takes the file's strictest level. Modes come from `shared/.../file_classes.json`.
- Byte offsets refer to the file's own bytes for plain UTF-8 (`store_text: false`); non-UTF-8 files are indexed with `store_text: true`.
- After a rule change, files whose level differs (and files with line ranges) are re-examined; unchanged texts keep their vectors. `.security_version` is marked applied only after the retag finishes.

## Design rules (RFC 0002 §2)

- One transaction per file.
- Integers inside, strings at the edge.
- Every file has a recorded outcome.
- Refuse before guessing.
- The index is derived data: rebuild beside the old one, never migrate in place (no customers, no compat work).
- Index size ≤ 0.25× the source bytes.
- Admission caps per file class live in `ingest/src/admission.rs`.
- Memory must not grow with the corpus.
- Security-critical code is ported behaviour for behaviour, with its tests.
- `docs/security.md`: every claim names a proving test (`crate/path::test_name`); a claim without one goes under "Not yet". Update it with any security change.
