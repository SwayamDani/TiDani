"""E10 — the question socket (``/relay/ws``) and the node-log socket, under every kind of input.

Through the gateway, as the web UI connects: questions are UserDO's. Whatever a client sends,
it answers with frames from the documented
set, error codes from the documented set, and never ``internal``; a refused
connection is refused with a documented close code; and the socket stays
usable after a bad frame. See ``cloud/api/frontend.md`` and ``cloud/workers/control/src/user.ts``.
"""

from __future__ import annotations

import asyncio
import json
import uuid

import httpx
import pytest
import websockets
from websockets.exceptions import ConnectionClosed, InvalidStatus

from tests.conftest import GATEWAY, GATEWAY_WS, Stack, register

pytestmark = pytest.mark.e2e

# hello (on connect), started (a question's sid) and reauthed are UserDO's protocol frames.
FRAME_TYPES = {"hello", "started", "reauthed", "thinking_step", "token", "done", "error"}
ERROR_CODES = {
    "busy", "invalid_request", "too_large", "deadline_exceeded", "llm_unavailable", "relay_disconnected",
    "backpressure", "cancelled", "no_nodes", "node_offline", "node_error", "grant_rejected",
}
OK = "What does the company handbook say about office hours?"


async def _exchange(token: str, payloads: list[str | bytes], *, timeout: float = 240.0,
                    per_frame_end: bool = True) -> list[list[dict]]:
    """Send each payload in turn; collect frames until its done/error. One socket for all of them."""
    out: list[list[dict]] = []
    async with websockets.connect(f"{GATEWAY_WS}/relay/ws", subprotocols=[token], open_timeout=30,
                                  max_size=None) as ws:
        for payload in payloads:
            await ws.send(payload)
            frames: list[dict] = []
            while True:
                frame = json.loads(await asyncio.wait_for(ws.recv(), timeout))
                frames.append(frame)
                if frame.get("type") in ("done", "error") and per_frame_end:
                    break
            out.append(frames)
    return out


def _check(frames: list[dict]) -> dict:
    """Every frame is a known type; the last is done or a coded error. Returns the last."""
    for frame in frames:
        assert frame.get("type") in FRAME_TYPES, frame
        if frame["type"] == "error":
            assert frame.get("code") in ERROR_CODES, frame
            assert isinstance(frame.get("message"), str) and frame["message"], frame
    assert frames[-1]["type"] in ("done", "error")
    return frames[-1]


def _run(coro):  # type: ignore[no-untyped-def]
    return asyncio.run(coro)


# ── Refused connections ──────────────────────────────────────────────────


def _refused(url: str, subprotocols: list[str] | None = None) -> int:
    async def attempt() -> int:
        try:
            async with websockets.connect(url, subprotocols=subprotocols, open_timeout=15) as ws:
                await ws.recv()
        except InvalidStatus as exc:
            return exc.response.status_code
        except ConnectionClosed as exc:
            return exc.rcvd.code if exc.rcvd else 0
        return 0
    return _run(attempt())


def test_e10_connections_without_a_valid_token_are_refused(stack: Stack) -> None:
    assert _refused(f"{GATEWAY_WS}/relay/ws") in (403, 4001)
    assert _refused(f"{GATEWAY_WS}/relay/ws", ["not-a-token"]) in (403, 4003)
    assert _refused(f"{GATEWAY_WS}/relay/ws", ["a.b.c"]) in (403, 4003)


def test_e10_an_account_without_a_workspace_is_refused(stack: Stack) -> None:
    email = f"loner-{uuid.uuid4().hex[:8]}@e2e.example"
    token = register(email)
    assert _refused(f"{GATEWAY_WS}/relay/ws", [token]) in (403, 4004)


def test_e10_a_signed_out_token_is_refused(stack: Stack) -> None:
    email = f"leaver-{uuid.uuid4().hex[:8]}@e2e.example"
    token = register(email)
    httpx.post(f"{GATEWAY}/auth/sign-out", headers={"Authorization": f"Bearer {token}"}, timeout=30)
    assert _refused(f"{GATEWAY_WS}/relay/ws", [token]) in (403, 4003)


def test_e10_the_query_string_token_still_works(stack: Stack) -> None:
    async def ask() -> list[dict]:
        async with websockets.connect(f"{GATEWAY_WS}/relay/ws?token={stack.token('owner-a')}", open_timeout=30) as ws:
            await ws.send(json.dumps({"prompt": OK}))
            frames = []
            while not frames or frames[-1].get("type") not in ("done", "error"):
                frames.append(json.loads(await asyncio.wait_for(ws.recv(), 240)))
            return frames
    assert _check(_run(ask()))["type"] == "done"


# ── Frames that are not a valid question ─────────────────────────────────

INVALID = [
    "not json", "", "   ", "{", "[]", "null", "42", '"a string"', "true", "{}",
    json.dumps({"prompt": None}), json.dumps({"prompt": 5}), json.dumps({"prompt": ["a"]}),
    json.dumps({"prompt": {"text": "hi"}}), json.dumps({"prompt": ""}),
    json.dumps({"prompt": "hi", "scope": "galaxy"}), json.dumps({"prompt": "hi", "scope": 3}),
    json.dumps({"prompt": "hi", "node_filter": "laptop"}), json.dumps({"prompt": "hi", "node_filter": [1, 2]}),
    json.dumps({"prompt": "hi", "node_filter": ["n"] * 300}),
    json.dumps({"prompt": "hi", "conversation_id": 123}), json.dumps({"prompt": "hi", "conversation_id": "x" * 65}),
    json.dumps({"prompt": "hi", "deep_mode": "maybe"}),
    "[" * 5000 + "]" * 5000,  # nesting deep enough to trouble a recursive parser
    '{"prompt": "\\ud800"}',  # a lone surrogate
]


def test_e10_every_malformed_frame_gets_a_coded_error_and_the_socket_keeps_working(stack: Stack) -> None:
    replies = _run(_exchange(stack.token("owner-c"), [*INVALID, json.dumps({"prompt": OK})]))
    for payload, frames in zip(INVALID, replies[:-1], strict=True):
        last = _check(frames)
        assert last["type"] == "error" and last["code"] == "invalid_request", (payload[:60], frames)
    assert _check(replies[-1])["type"] == "done"  # still usable


def test_e10_a_prompt_over_the_limit_is_too_large(stack: Stack) -> None:
    [frames] = _run(_exchange(stack.token("owner-c"), [json.dumps({"prompt": "x" * 16_001})]))
    assert _check(frames)["code"] == "too_large"


def test_e10_a_binary_frame_is_an_invalid_request_not_a_crash(stack: Stack) -> None:
    replies = _run(_exchange(stack.token("owner-c"), [b"\x00\x01binary", json.dumps({"prompt": OK})]))
    assert _check(replies[0])["code"] == "invalid_request"
    assert _check(replies[1])["type"] == "done"


# ── Valid but unusual questions ──────────────────────────────────────────

UNUSUAL = [
    " ", "?", "a", "x" * 15_999, "مرحبا، ما هي ساعات العمل؟", "營業時間是什麼時候？", "👋🏽🧑‍💻 hours?",
    "zero\u200bwidth‍joiners", "control\x07chars\x1b[31m", "nul\u0000byte", "'; DROP TABLE users;--",
    "<script>alert(1)</script><img src=x onerror=alert(1)>", "{{7*7}} ${jndi:ldap://x} %s%s%n",
    'quoted "Projekt Alpha" and `code_name`', "sales.csv", "../../etc/passwd", "summarise everything",
]


@pytest.mark.parametrize("prompt", UNUSUAL, ids=[f"unusual-{i}" for i in range(len(UNUSUAL))])
def test_e10_any_valid_prompt_is_answered_or_refused_with_a_code(stack: Stack, prompt: str) -> None:
    [frames] = _run(_exchange(stack.token("owner-a"), [json.dumps({"prompt": prompt})]))
    last = _check(frames)
    assert last["type"] == "done" or last["code"] != "internal", frames[-3:]


@pytest.mark.parametrize("extra", [
    {"deep_mode": True}, {"scope": "company"}, {"scope": "team"}, {"node_filter": []},
    {"node_filter": ["no-such-node"]}, {"conversation_id": str(uuid.uuid4())}, {"conversation_id": "not-a-uuid"},
    {"unknown_field": "ignored"},
], ids=lambda e: next(iter(e)))
def test_e10_every_option_is_handled(stack: Stack, extra: dict) -> None:
    [frames] = _run(_exchange(stack.token("owner-a"), [json.dumps({"prompt": OK, **extra})], timeout=420))
    _check(frames)


def test_e10_another_persons_conversation_is_not_continued(stack: Stack) -> None:
    [mine] = _run(_exchange(stack.token("owner-a"), [json.dumps({"prompt": OK})]))
    conversation = _check(mine)["conversation_id"]
    [theirs] = _run(_exchange(stack.token("high-a"), [json.dumps({"prompt": OK, "conversation_id": conversation})]))
    last = _check(theirs)
    assert last["type"] == "error" or last["conversation_id"] != conversation


# ── Session behaviour ────────────────────────────────────────────────────


def test_e10_a_second_question_while_one_runs_is_busy(stack: Stack) -> None:
    async def run() -> list[dict]:
        async with websockets.connect(f"{GATEWAY_WS}/relay/ws", subprotocols=[stack.token("owner-a")],
                                      open_timeout=30) as ws:
            await ws.send(json.dumps({"prompt": OK}))
            await ws.send(json.dumps({"prompt": OK}))
            frames: list[dict] = []
            while sum(f.get("type") in ("done", "error") for f in frames) < 2:
                frames.append(json.loads(await asyncio.wait_for(ws.recv(), 240)))
            return frames
    frames = _run(run())
    ends = [f for f in frames if f["type"] in ("done", "error")]
    assert {"busy"} == {f.get("code") for f in ends if f["type"] == "error"}
    assert any(f["type"] == "done" for f in ends)


def test_e10_closing_mid_answer_leaves_the_stack_healthy(stack: Stack) -> None:
    async def drop() -> None:
        async with websockets.connect(f"{GATEWAY_WS}/relay/ws", subprotocols=[stack.token("owner-a")],
                                      open_timeout=30) as ws:
            await ws.send(json.dumps({"prompt": OK, "deep_mode": True}))
    for _ in range(3):
        _run(drop())
    [frames] = _run(_exchange(stack.token("owner-a"), [json.dumps({"prompt": OK})]))
    assert _check(frames)["type"] == "done"


def test_e10_many_people_at_once_are_all_answered(stack: Stack) -> None:
    async def many() -> list[list[list[dict]]]:
        return await asyncio.gather(*(
            _exchange(stack.token(user), [json.dumps({"prompt": OK})])
            for user in ("owner-a", "high-a", "low-a", "owner-b", "owner-c", "member-c") * 2
        ))
    for [frames] in _run(many()):
        _check(frames)


# ── The node-log socket ──────────────────────────────────────────────────


def test_e10_node_logs_are_for_node_admins_only(stack: Stack) -> None:
    url = f"{GATEWAY_WS}/relay/nodes/laptop/logs"
    assert _refused(url) in (403, 4001)
    assert _refused(url, ["garbage"]) in (403, 4003)
    assert _refused(url, [stack.token("low-a")]) in (403, 4003)  # a member, not an admin of the node
    assert _refused(f"{GATEWAY_WS}/relay/nodes/no-such-node/logs", [stack.token("owner-a")]) in (403, 4003)

    async def watch() -> list[dict]:
        frames: list[dict] = []
        async with websockets.connect(url, subprotocols=[stack.token("owner-a")], open_timeout=30) as ws:
            await ws.send("ignored: the log socket is one-way")
            await ws.send(b"\x00binary")
            try:
                while len(frames) < 3:
                    frames.append(json.loads(await asyncio.wait_for(ws.recv(), 5)))
            except TimeoutError:
                pass
        return frames
    for frame in _run(watch()):
        assert frame.get("type") in ("log_line", "error"), frame
        if frame["type"] == "error":
            assert frame.get("code") in ERROR_CODES and frame.get("message"), frame
