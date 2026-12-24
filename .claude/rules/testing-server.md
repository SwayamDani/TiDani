---
paths:
  - "testing-server/**"
---

# testing-server/ — local OpenAI-compatible LLM server

Python/uv (FastAPI, uvicorn, sentence-transformers, torch, faster-whisper) on the dev GPU box. It serves the cloud's QueryDO calls (`cloud/packages/context/src/llm.ts`). Staging reaches it at `https://llm-staging.example.com` through a Cloudflare Tunnel, so changes here affect staging immediately.

- Endpoints (`main.py`):
  - `/health`
  - `/v1/chat/completions`, relayed to per-model `llama-server`, with models read from Ollama's files
  - `/v1/embeddings`, `/v1/models`, `/tokenize`, `/v1/rerank`, `/v1/audio/transcriptions`
- Keep the OpenAI-compatible surface: the cloud and e2e call it with OpenAI-shaped requests. `test_orchestrator_contract.py` mimics those calls on purpose.
- Auth: the Bearer `API_KEY` must equal the query Worker's `LLM_API_KEY`. `API_KEY` and `TUNNEL_TOKEN` live in `.env` (gitignored); only `.env.example` is tracked.
- Config (`.env.example`): `CHAT_MODELS`, `CHAT_DEVICE`, `RERANK_DEVICE`, `RERANKER_MODEL`, `WHISPER_MODEL`, `PORT`, `TUNNEL` (off for local Workers such as router-lab).
- Commands (from `testing-server/`): `uv run run.py` serves :8080. `uv run pytest` uses the real models, no stubs. No CI covers this.
