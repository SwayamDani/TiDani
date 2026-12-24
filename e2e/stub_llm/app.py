"""A deterministic, OpenAI-compatible stand-in for the self-hosted LLM server.

Every pipeline stage gets an answer it can parse, and synthesis echoes back
exactly what it was given — so a test can assert which retrieved text reached
the model by looking for the corpus markers in the answer. Every request is
also recorded and can be read back from ``GET /_requests`` (and cleared with
``DELETE /_requests``), which is how the canary tests check what left the
pipeline.
"""

from __future__ import annotations

import hashlib
import json
import math
import re
import time
import uuid
from collections.abc import Iterator
from typing import Any

from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse, StreamingResponse

app = FastAPI(title="stub-llm")
# A request containing this fails with a 500 that quotes it.
FAIL = "E2E-FAIL"
# A streamed answer to a request containing this comes a chunk every SLOW_SECONDS: long
# enough to drop a socket, or restart a Worker, while it streams (e2e/userdo_local.py).
SLOW = "E2E-SLOW"
SLOW_SECONDS = 0.5
_REQUESTS: list[dict[str, Any]] = []


def _system(messages: list[dict[str, Any]]) -> str:
    return " ".join(m.get("content") or "" for m in messages if m.get("role") == "system")


def _last_user(messages: list[dict[str, Any]]) -> str:
    for m in reversed(messages):
        if m.get("role") == "user":
            return str(m.get("content") or "")
    return ""


def _question(user: str) -> str:
    """The question at the end of a prompt (``Question: ...``), or the whole message."""
    marker = user.rfind("Question:")
    return user[marker + len("Question:"):].strip() if marker >= 0 else user.strip()


def _preprocess(user: str) -> str:
    return json.dumps({
        # A short question is searched as asked; a long one is condensed to its last sentence.
        "queries": [_question(user) if len(_question(user)) <= 1000 else _question(user).rsplit(". ", 1)[-1][-1000:]],
        "verticals": ["text", "code", "tabular"],
        "intent": "e2e",
        "entities": {},
        "query_type": "search",
    })


def _sql(user: str) -> str:
    match = re.search(r"^([A-Za-z_][A-Za-z0-9_]*)\(", user, flags=re.MULTILINE)
    table = match.group(1) if match else "missing_table"
    return f"SELECT * FROM {table} LIMIT 5"


def _answer(messages: list[dict[str, Any]]) -> str:
    """Pick the stage from the system prompt; synthesis echoes the final user message."""
    system = _system(messages).lower()
    user = _last_user(messages)
    if "query analysis" in system:
        return _preprocess(user)
    if "duckdb sql" in system:
        return _sql(user)
    if "search query generator" in system:
        return "DONE" if "<finding>" in user else _question(user)[:100]
    # A real model cites the documents it used as [N]; the stub cites every one it was given, so
    # what the router measures (which nodes' documents an answer cited) has something to count.
    cited = " ".join(f"[{n}]" for n in dict.fromkeys(re.findall(r'<document id="(\d+)"', user)))
    return "ECHO>>\n" + user + (f"\n\nCited: {cited}" if cited else "")


def _chunks(text: str, size: int = 64) -> Iterator[str]:
    for i in range(0, len(text), size):
        yield text[i : i + size]


@app.get("/v1/models")
async def models() -> dict[str, Any]:
    return {"object": "list", "data": [{"id": "stub", "object": "model", "max_model_len": 32_768}]}


@app.post("/v1/chat/completions")
async def chat(request: Request) -> Any:
    body = await request.json()
    _REQUESTS.append({"path": "/v1/chat/completions", "body": body, "ts": time.time()})
    messages = body.get("messages", [])
    if any(FAIL in str(m.get("content") or "") for m in messages):
        # A failing LLM whose error quotes the request, as real servers do: the
        # canary test checks that the quote goes no further than the orchestrator.
        return JSONResponse({"error": {"message": f"model overloaded while reading: {_last_user(messages)[:500]}",
                                       "type": "server_error"}}, status_code=500)
    text = _answer(messages)
    model = body.get("model", "stub")
    created = int(time.time())
    completion_id = f"chatcmpl-{uuid.uuid4().hex}"

    if not body.get("stream"):
        return JSONResponse({
            "id": completion_id, "object": "chat.completion", "created": created, "model": model,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
        })

    slow = any(SLOW in str(m.get("content") or "") for m in messages)

    def events() -> Iterator[str]:
        for piece in _chunks(text):
            if slow:
                time.sleep(SLOW_SECONDS)
            chunk = {
                "id": completion_id, "object": "chat.completion.chunk", "created": created, "model": model,
                "choices": [{"index": 0, "delta": {"content": piece}, "finish_reason": None}],
            }
            yield f"data: {json.dumps(chunk)}\n\n"
        yield "data: [DONE]\n\n"

    return StreamingResponse(events(), media_type="text/event-stream")


@app.post("/v1/embeddings")
async def embeddings(request: Request) -> dict[str, Any]:
    """A deterministic unit vector per text: the same text, the same vector, 384 dimensions like the nodes'."""
    body = await request.json()
    _REQUESTS.append({"path": "/v1/embeddings", "body": body, "ts": time.time()})
    texts = body.get("input", [])
    return {"object": "list", "model": body.get("model"), "data": [
        {"object": "embedding", "index": i, "embedding": _stub_vector(str(text))} for i, text in enumerate(texts)
    ]}


def _stub_vector(text: str) -> list[float]:
    seed = hashlib.sha256(text.encode()).digest()
    raw = [seed[i % len(seed)] / 255 - 0.5 for i in range(384)]
    norm = math.sqrt(sum(x * x for x in raw)) or 1.0
    return [x / norm for x in raw]


@app.post("/tokenize")
async def tokenize(request: Request) -> dict[str, Any]:
    """vLLM's /tokenize: a deterministic count (one token per four characters)."""
    body = await request.json()
    return {"count": (len(str(body.get("prompt", ""))) + 3) // 4, "max_model_len": 32_768, "tokens": []}


@app.post("/v1/audio/transcriptions")
async def transcribe(request: Request) -> dict[str, str]:
    _REQUESTS.append({"path": "/v1/audio/transcriptions", "body": None, "ts": time.time()})
    return {"text": "stub transcript"}


@app.get("/_requests")
async def recorded() -> list[dict[str, Any]]:
    return _REQUESTS


@app.delete("/_requests")
async def clear() -> dict[str, bool]:
    _REQUESTS.clear()
    return {"cleared": True}


@app.get("/healthz")
async def healthz() -> dict[str, str]:
    return {"status": "ok"}
