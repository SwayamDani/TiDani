"""
Testing server — serves every LLM call QueryDO makes (cloud/packages/context/src/llm.ts) from the
models in llama.py and models loaded here.

  GET  /health                      — liveness + each model server
  POST /v1/chat/completions         — OpenAI-compatible chat, relayed to the model's llama-server
  POST /v1/embeddings               — sentence-transformers, on the CPU

What QueryDO calls besides (openai_contract.py):
  GET  /v1/models                   — models with max_model_len
  POST /tokenize                    — exact counts with the model's Hugging Face tokenizer
  POST /v1/rerank                   — cross-encoder, Cohere/Jina format
  POST /v1/audio/transcriptions     — faster-whisper (CTranslate2), any audio format via PyAV

Every call is pinned by tests/test_orchestrator_contract.py, made as the orchestrator
made them with the OpenAI SDK (QueryDO makes the same calls over fetch; the orchestrator
was deleted at RFC 0001 P6.4): `uv run pytest`. Failures behave as an OpenAI server's do: a model
not served here is a 404 before any stream starts, an error mid-answer is an SSE `error` event the
SDK raises, unreadable audio is a 415 (the person is told to record again).
The tests use the real models, no stubs.
"""

import hmac
import json
import logging
import os
import time
from collections.abc import AsyncIterator
from typing import Any

import httpx
from fastapi import FastAPI, HTTPException, Request
from fastapi.middleware.cors import CORSMiddleware
from fastapi.responses import JSONResponse, StreamingResponse
from pydantic import BaseModel
from stats import counter

import llama

logger = logging.getLogger("swarm.server")
logger.setLevel(logging.INFO)
if not logger.handlers:
    _handler = logging.StreamHandler()
    _handler.setFormatter(
        logging.Formatter("%(asctime)s  %(levelname)-8s  %(name)s  %(message)s", "%H:%M:%S")
    )
    logger.addHandler(_handler)
    logger.propagate = False

# Bearer token QueryDO must supply via  Authorization: Bearer <token>
# Set API_KEY in your .env to a strong secret before exposing it through the tunnel.
_API_KEY: str = os.getenv("API_KEY", "")

app = FastAPI(title="Swarm LLM Testing Server", version="2.0.0")

# The OpenAI-compatible endpoints llama-server has no place for: /v1/models, /tokenize,
# /v1/rerank, /v1/audio/transcriptions.
from openai_contract import TORCH_DEVICE
from openai_contract import router as openai_contract_router

app.include_router(openai_contract_router)

# Inside the logger and the key check: a forwarded call is logged and authenticated like any.
import aux_proxy

aux_proxy.install(app)

app.add_middleware(
    CORSMiddleware,
    allow_origins=["*"],
    allow_methods=["*"],
    allow_headers=["*"],
)


@app.middleware("http")
async def request_logger(request: Request, call_next):
    start = time.perf_counter()
    response = await call_next(request)
    duration_ms = (time.perf_counter() - start) * 1000
    # The server's own keep-warm calls (warm.py) would fill the log every few seconds.
    if request.headers.get("X-Keep-Warm"):
        return response
    logger.info(
        "%s %s → %d  (%.0fms)",
        request.method,
        request.url.path,
        response.status_code,
        duration_ms,
    )
    return response


@app.middleware("http")
async def require_bearer(request: Request, call_next):
    if request.url.path == "/health":
        return await call_next(request)

    if _API_KEY:
        auth = request.headers.get("Authorization", "")
        if not auth.startswith("Bearer ") or not hmac.compare_digest(auth[len("Bearer "):], _API_KEY):
            logger.warning("Rejected unauthenticated request to %s", request.url.path)
            return JSONResponse(status_code=401, content={"detail": "Invalid or missing API key"})

    return await call_next(request)


# ---------------------------------------------------------------------------
# Schemas
# ---------------------------------------------------------------------------


# OpenAI-compatible schemas
class OAIMessage(BaseModel):
    role: str
    content: str


class OAIChatRequest(BaseModel):
    model: str
    messages: list[OAIMessage]
    stream: bool = False
    temperature: float | None = None
    max_tokens: int | None = None
    stream_options: dict | None = None


# ---------------------------------------------------------------------------
# Health & models
# ---------------------------------------------------------------------------


async def _up(url: str, client: httpx.AsyncClient) -> str:
    try:
        return "up" if (await client.get(f"{url}/health")).status_code == 200 else "unreachable"
    except httpx.HTTPError:
        return "unreachable"


@app.get("/health")
async def health():
    async with httpx.AsyncClient(timeout=5) as client:
        servers = {name: await _up(chat.url, client) for name, chat in llama.CHATS.items()}
        if llama.CHATS:  # the aux role (run.py) has no llama-servers
            servers["reranker"] = await _up(llama.RERANK_URL, client)
    aux = await aux_proxy.status()
    if aux:
        servers["aux"] = aux
    return {"status": "ok", "models": servers}


@app.get("/stats")
async def stats():
    return counter.summary()


@app.delete("/stats")
async def reset_stats():
    counter.reset()
    return {"status": "reset"}


# ---------------------------------------------------------------------------
# /v1/chat/completions  (what QueryDO calls with LLM_API_URL pointed at this server)
# ---------------------------------------------------------------------------


@app.post("/v1/chat/completions")
async def oai_chat(req: OAIChatRequest):
    logger.info(
        "oai_chat  model=%s  stream=%s  messages=%d  temperature=%s  max_tokens=%s",
        req.model, req.stream, len(req.messages), req.temperature, req.max_tokens,
    )
    chat = llama.CHATS.get(req.model)
    if chat is None:
        raise HTTPException(status_code=404, detail=f"model {req.model!r} not found")
    # Left on, a Qwen spends max_tokens reasoning and the answer comes back empty.
    payload = {**req.model_dump(exclude_none=True, exclude={"stream_options"}),
               "chat_template_kwargs": {"enable_thinking": False}}
    url = f"{chat.url}/v1/chat/completions"

    if req.stream:
        # Always asked for: stats need it, whether or not the caller does.
        payload["stream_options"] = {"include_usage": True}
        client, response = await _open_chat(url, payload)
        include_usage = bool((req.stream_options or {}).get("include_usage"))
        return StreamingResponse(_relay(client, response, req.model, include_usage), media_type="text/event-stream")

    async with httpx.AsyncClient(timeout=120) as client:
        try:
            r = await client.post(url, json=payload)
            r.raise_for_status()
        except httpx.HTTPStatusError as e:
            raise HTTPException(status_code=e.response.status_code, detail=_error(e.response.text)) from e
        except httpx.HTTPError as e:
            raise HTTPException(status_code=502, detail=f"llama-server unreachable: {e}") from e

    body = r.json()
    usage = body.get("usage") or {}
    counter.record(req.model, usage.get("prompt_tokens") or 0, usage.get("completion_tokens") or 0)
    return body


class EmbeddingsRequest(BaseModel):
    model: str
    input: list[str]


_embedders: dict[str, Any] = {}


def _get_embedder(name: str):
    if name not in _embedders:
        logger.info("embed  loading model=%s (first request, one-time cold start)...", name)
        from sentence_transformers import SentenceTransformer
        _embedders[name] = SentenceTransformer(name, device=TORCH_DEVICE)
        logger.info("embed  model=%s loaded", name)
    return _embedders[name]


@app.post("/v1/embeddings")
async def embeddings(req: EmbeddingsRequest):
    """OpenAI's shape, for routing: plain encoding of each text, as the aligner's ``embed_query`` does."""
    logger.info("embed  model=%s  texts=%d", req.model, len(req.input))
    vectors = _get_embedder(req.model).encode(req.input, convert_to_numpy=True, normalize_embeddings=True)
    return {"object": "list", "model": req.model, "data": [
        {"object": "embedding", "index": i, "embedding": v.tolist()} for i, v in enumerate(vectors)
    ]}


# ---------------------------------------------------------------------------
# Streaming helpers
# ---------------------------------------------------------------------------


async def _open_chat(url: str, payload: dict) -> tuple[httpx.AsyncClient, httpx.Response]:
    """Start a streamed chat. A failure to start (a prompt too long, the server down) becomes
    an HTTP error *before* any SSE is sent, as an OpenAI server answers."""
    client = httpx.AsyncClient(timeout=httpx.Timeout(120, connect=5))
    try:
        response = await client.send(client.build_request("POST", url, json=payload), stream=True)
    except httpx.HTTPError as e:
        await client.aclose()
        raise HTTPException(status_code=502, detail=f"llama-server unreachable: {e}") from e
    if response.status_code != 200:
        body = (await response.aread()).decode(errors="replace")
        await response.aclose()
        await client.aclose()
        raise HTTPException(status_code=response.status_code, detail=_error(body))
    return client, response


def _error(body: str) -> str:
    try:
        return str(json.loads(body)["error"]["message"])
    except (json.JSONDecodeError, KeyError, TypeError):
        return body


def _sse(obj: dict) -> bytes:
    return f"data: {json.dumps(obj)}\n\n".encode()


async def _relay(client: httpx.AsyncClient, response: httpx.Response, model: str,
                 include_usage: bool) -> AsyncIterator[bytes]:
    """Relay llama-server's chat.completion.chunk events; records token stats.

    A failure after the stream has started (an ``error:`` line, or the stream ending before
    ``[DONE]``) is sent as an ``error`` event, which the OpenAI SDK raises: never a silently
    empty answer.
    """
    try:
        async for line in response.aiter_lines():
            if line.startswith("error:"):
                yield _sse({"error": {"message": _error(line.removeprefix("error:").strip()), "type": "server_error"}})
                return
            if not line.startswith("data: "):
                continue
            data = line.removeprefix("data: ")
            if data == "[DONE]":
                yield b"data: [DONE]\n\n"
                return
            chunk = json.loads(data)
            usage = chunk.get("usage")
            if usage:
                counter.record(model, usage.get("prompt_tokens") or 0, usage.get("completion_tokens") or 0)
                if not include_usage:
                    continue
            yield f"data: {data}\n\n".encode()
        yield _sse({"error": {"message": "llama-server ended the stream early", "type": "server_error"}})
    except httpx.HTTPError as e:
        yield _sse({"error": {"message": f"llama-server stream failed: {e}", "type": "server_error"}})
    finally:
        await response.aclose()
        await client.aclose()
