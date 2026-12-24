"""A stand-in for Sentry, Langfuse and PostHog that records everything sent to it.

Every request, to any path, is kept: Sentry envelopes (``/api/<project>/envelope/``),
Langfuse's OTLP traces (``/api/public/otel/v1/traces``) and PostHog batches
(``/batch/``). Bodies are decompressed (gzip, brotli) and kept as text, so a
test can search them for canaries. ``GET /_captured`` reads them back,
``DELETE /_captured`` clears them (REMEDIATION_PLAN.md P6.6).
"""

from __future__ import annotations

import gzip
import zlib
from typing import Any

import brotli
from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse

app = FastAPI(title="stub-telemetry")
_CAPTURED: list[dict[str, Any]] = []


def _decode(body: bytes, encoding: str) -> str:
    if encoding == "gzip":
        body = gzip.decompress(body)
    elif encoding == "br":
        body = brotli.decompress(body)
    elif encoding == "deflate":
        body = zlib.decompress(body)
    return body.decode("utf-8", errors="replace")


@app.get("/healthz")
async def healthz() -> dict[str, str]:
    return {"status": "ok"}


@app.get("/_captured")
async def captured() -> list[dict[str, Any]]:
    return _CAPTURED


@app.delete("/_captured")
async def clear() -> dict[str, int]:
    count = len(_CAPTURED)
    _CAPTURED.clear()
    return {"cleared": count}


@app.api_route("/{path:path}", methods=["GET", "POST", "PUT"])
async def anything(path: str, request: Request) -> JSONResponse:
    body = await request.body()
    _CAPTURED.append({
        "path": "/" + path, "method": request.method,
        "body": _decode(body, request.headers.get("content-encoding", "")) if body else "",
    })
    return JSONResponse({})
