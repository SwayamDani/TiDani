"""aux_proxy: the front door hands GPU-free endpoints to the other server, and answers them
itself when the other is down. A stand-in app plays both servers; no models."""
from __future__ import annotations

import time

import aux_proxy
import httpx
import pytest
from fastapi import FastAPI, HTTPException, Request

calls: list[dict] = []
REAL_CLIENT = httpx.AsyncClient  # the tests' own calls, while aux_proxy's is replaced


def _front() -> FastAPI:
    app = FastAPI()
    aux_proxy.install(app)

    @app.post("/v1/embeddings")
    async def local_embed(request: Request):
        return {"served_by": "front"}

    @app.post("/v1/rerank")
    async def local_rerank(request: Request):
        return {"served_by": "front"}

    return app


def _aux_handler(status: int = 200, fail: bool = False):
    def handler(request: httpx.Request) -> httpx.Response:
        if fail:
            raise httpx.ConnectError("tunnel closed")
        calls.append({"path": request.url.path, "auth": request.headers.get("authorization"),
                      "body": request.content})
        return httpx.Response(status, json={"served_by": "aux"})
    return handler


@pytest.fixture(autouse=True)
def _setup(monkeypatch):
    calls.clear()
    monkeypatch.setattr(aux_proxy, "AUX_URL", "http://aux.test")
    monkeypatch.setattr(aux_proxy, "AUX_KEY", "aux-secret")
    monkeypatch.setattr(aux_proxy, "AUX_PATHS", {"/v1/embeddings"})
    monkeypatch.setattr(aux_proxy, "_down_until", 0.0)


def _use(monkeypatch, handler):
    real = REAL_CLIENT
    monkeypatch.setattr(aux_proxy.httpx, "AsyncClient",
                        lambda **kw: real(transport=httpx.MockTransport(handler), **{k: v for k, v in kw.items() if k != "transport"}))


async def _post(path: str):
    async with REAL_CLIENT(transport=httpx.ASGITransport(app=_front()), base_url="http://front") as c:
        return await c.post(path, json={"input": ["hi"]})


async def test_forwarded_with_aux_key(monkeypatch):
    _use(monkeypatch, _aux_handler())
    r = await _post("/v1/embeddings")
    assert r.json() == {"served_by": "aux"}
    assert calls[0]["auth"] == "Bearer aux-secret" and b'"hi"' in calls[0]["body"]


async def test_path_not_listed_stays_here(monkeypatch):
    _use(monkeypatch, _aux_handler())
    assert (await _post("/v1/rerank")).json() == {"served_by": "front"} and not calls


async def test_unreachable_answers_here_and_cools_down(monkeypatch):
    _use(monkeypatch, _aux_handler(fail=True))
    assert (await _post("/v1/embeddings")).json() == {"served_by": "front"}
    _use(monkeypatch, _aux_handler())  # back up, but not tried during the cooldown
    assert (await _post("/v1/embeddings")).json() == {"served_by": "front"} and not calls
    monkeypatch.setattr(aux_proxy, "_down_until", time.monotonic() - 1)
    assert (await _post("/v1/embeddings")).json() == {"served_by": "aux"}


async def test_cloudflare_gateway_error_falls_back(monkeypatch):
    _use(monkeypatch, _aux_handler(status=530))
    assert (await _post("/v1/embeddings")).json() == {"served_by": "front"}


async def test_client_error_is_the_answer(monkeypatch):
    _use(monkeypatch, _aux_handler(status=404))
    r = await _post("/v1/embeddings")
    assert r.status_code == 404 and r.json() == {"served_by": "aux"}


async def test_no_aux_url_is_a_no_op(monkeypatch):
    monkeypatch.setattr(aux_proxy, "AUX_URL", "")
    assert (await _post("/v1/embeddings")).json() == {"served_by": "front"}
