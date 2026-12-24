"""Keeping the models ready, so no question meets a cold one.

- ``warm_up()``: before the tunnel connects, runs one small real call through every model this
  server answers with (each chat model, the embedder, the tokenizers, the reranker, and
  Whisper). It goes through the app's own endpoints, so it fills the same caches a request
  does. A model that fails to warm is logged and skipped: the server still starts.
- ``keep_warm()``: a background thread that repeats the small calls every ``KEEP_WARM_SECONDS``
  (45 by default; 0 turns it off). After about a minute without a request the embedder took 2 s
  to answer instead of 100 ms, which is longer than QueryDO waits for routing.

Settings: ``EMBED_MODELS`` (comma-separated, default what QueryDO embeds with),
``WARM_WHISPER`` (on by default: it is the slowest to load), ``KEEP_WARM_SECONDS``.
"""
from __future__ import annotations

import logging
import os
import threading
import time

import httpx

import llama

logger = logging.getLogger("swarm.server")

EMBED_MODELS = [m.strip() for m in os.getenv("EMBED_MODELS", "BAAI/bge-small-en-v1.5").split(",") if m.strip()]
KEEP_WARM_SECONDS = float(os.getenv("KEEP_WARM_SECONDS", "45"))
WARM_WHISPER = os.getenv("WARM_WHISPER", "on").lower() not in ("off", "0", "false", "no")

# Marks our own calls so the request log can leave them out.
HEADER = "X-Keep-Warm"


def _calls() -> list[tuple[str, str, dict]]:
    """(label, path, json body) of one small call per model."""
    from openai_contract import RERANKER_MODEL

    calls: list[tuple[str, str, dict]] = []
    for name in llama.CHATS:
        calls.append((f"tokenizer {name}", "/tokenize", {"model": name, "prompt": "warm"}))
        calls.append((f"chat {name}", "/v1/chat/completions",
                      {"model": name, "messages": [{"role": "user", "content": "Reply with ok."}], "max_tokens": 2}))
    for name in EMBED_MODELS:
        calls.append((f"embed {name}", "/v1/embeddings", {"model": name, "input": ["warm"]}))
    calls.append((f"rerank {RERANKER_MODEL}", "/v1/rerank",
                  {"model": RERANKER_MODEL, "query": "warm", "documents": ["warm up", "something else"]}))
    return calls


def _headers() -> dict[str, str]:
    key = os.getenv("API_KEY", "")
    return {HEADER: "1", **({"Authorization": f"Bearer {key}"} if key else {})}


def warm_up() -> None:
    """Load everything now, in this process, before anything can ask for it."""
    from fastapi.testclient import TestClient

    import main  # the same module uvicorn serves, so the caches are shared

    started = time.perf_counter()
    with TestClient(main.app) as client:
        for label, path, body in _calls():
            began = time.perf_counter()
            try:
                response = client.request("GET" if path == "/v1/models" else "POST", path, json=body, headers=_headers())
                outcome = "ok" if response.status_code == 200 else f"HTTP {response.status_code}"
            except Exception as exc:  # noqa: BLE001 — one model failing must not stop the others
                outcome = type(exc).__name__
            print(f"[warm] {label}: {outcome} ({time.perf_counter() - began:.1f}s)", flush=True)
    if WARM_WHISPER:
        began = time.perf_counter()
        try:
            import numpy as np

            from openai_contract import WHISPER_MODEL, _transcribe

            _transcribe(np.zeros(16_000, dtype=np.float32), WHISPER_MODEL)
            outcome = "ok"
        except Exception as exc:  # noqa: BLE001
            outcome = type(exc).__name__
        print(f"[warm] whisper: {outcome} ({time.perf_counter() - began:.1f}s)", flush=True)
    print(f"[warm] ready in {time.perf_counter() - started:.1f}s", flush=True)


def keep_warm(port: int) -> threading.Thread | None:
    """Repeat the small calls against the running server until the process ends."""
    if KEEP_WARM_SECONDS <= 0:
        return None

    def loop() -> None:
        # Not the first round: warm_up has just done it.
        while True:
            time.sleep(KEEP_WARM_SECONDS)
            with httpx.Client(base_url=f"http://127.0.0.1:{port}", timeout=60) as client:
                for label, path, body in _calls():
                    try:
                        client.post(path, json=body, headers=_headers())
                    except httpx.HTTPError as exc:
                        logger.warning("keep-warm %s failed: %s", label, type(exc).__name__)

    thread = threading.Thread(target=loop, name="keep-warm", daemon=True)
    thread.start()
    return thread
