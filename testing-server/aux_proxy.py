"""Hand the endpoints that need no GPU to a second server, with this one as the front door.

Set ``AUX_URL`` (the other server's tunnel hostname) and ``AUX_KEY`` (its ``API_KEY``): a
request for one of ``AUX_PATHS`` goes there as it came, and the answer comes back as it
went. QueryDO still sees one server. When the other cannot be reached (down, tunnel closed,
a gateway error from Cloudflare), the request is answered here instead, slower but answered.
A 4xx or any other answer from the other server is the answer: a model it does not have is a
404 as it would be here.

``AUX_PATHS`` defaults to the endpoints a CPU does well. ``/v1/rerank`` stays here: its
default model runs on this machine's Intel GPU.

The other server runs this same code with ``ROLE=aux`` (run.py): no chat models, no GPU.
"""
from __future__ import annotations

import logging
import os
import time

import httpx
from fastapi import FastAPI, Request
from fastapi.responses import Response

logger = logging.getLogger("swarm.server")

AUX_URL = os.getenv("AUX_URL", "").rstrip("/")
AUX_KEY = os.getenv("AUX_KEY", "")
AUX_PATHS = {p.strip() for p in os.getenv(
    "AUX_PATHS", "/v1/embeddings,/v1/audio/transcriptions,/tokenize").split(",") if p.strip()}
AUX_TIMEOUT = float(os.getenv("AUX_TIMEOUT", "120"))
# After a failure the other server is not tried again for this long, so a dead one costs one
# connect timeout, not one per request.
AUX_COOLDOWN = float(os.getenv("AUX_COOLDOWN", "15"))
_FORWARD_HEADERS = ("content-type", "accept")
_RETURN_HEADERS = ("content-type",)

_down_until = 0.0


def _gateway_error(status: int) -> bool:
    return status in (502, 503, 504) or 520 <= status <= 530  # Cloudflare's, tunnel down


async def forward(request: Request, call_next):
    global _down_until
    if not AUX_URL or request.url.path not in AUX_PATHS or request.method != "POST":
        return await call_next(request)
    if time.monotonic() < _down_until:
        return await call_next(request)

    headers = {k: v for k, v in request.headers.items() if k in _FORWARD_HEADERS}
    if AUX_KEY:
        headers["Authorization"] = f"Bearer {AUX_KEY}"
    body = await request.body()
    try:
        async with httpx.AsyncClient(timeout=httpx.Timeout(AUX_TIMEOUT, connect=5)) as client:
            r = await client.post(f"{AUX_URL}{request.url.path}", content=body, headers=headers)
        if _gateway_error(r.status_code):
            raise httpx.HTTPError(f"status {r.status_code}")
    except httpx.HTTPError as exc:
        _down_until = time.monotonic() + AUX_COOLDOWN
        logger.warning("aux %s unreachable (%s): answering here", request.url.path, type(exc).__name__)
        return await call_next(request)
    _down_until = 0.0
    return Response(r.content, status_code=r.status_code,
                    headers={k: v for k, v in r.headers.items() if k in _RETURN_HEADERS})


async def status() -> str | None:
    """``up`` / ``unreachable`` for /health; None when no other server is set."""
    if not AUX_URL:
        return None
    try:
        async with httpx.AsyncClient(timeout=5) as client:
            return "up" if (await client.get(f"{AUX_URL}/health")).status_code == 200 else "unreachable"
    except httpx.HTTPError:
        return "unreachable"


def install(app: FastAPI) -> None:
    app.middleware("http")(forward)
