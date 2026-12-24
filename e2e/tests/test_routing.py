"""E14 — routing through the whole stack (RFC 0001 P8).

The setting goes from an admin through OrgDO's outbox to RouterDO, a question in shadow still
reaches every node, and what it cited comes back to the gate. The stub LLM's embeddings are a
hash, so this checks the plumbing; whether routing picks the right node takes real models.
"""

from __future__ import annotations

import asyncio
import base64
import json
import re
import threading
import time
from collections.abc import Iterator
from typing import Any

import httpx
import numpy as np
import pytest
import websockets
from swarm_contracts import node_connect

from tests.conftest import (
    GATEWAY,
    GATEWAY_WS,
    PASSWORD,
    QUESTION,
    ROUTING_QUESTIONS,
    Stack,
    _post,
    _wait_for,
    add_member,
    register_node,
)

pytestmark = pytest.mark.e2e


def _routing(stack: Stack, user: str) -> httpx.Response:
    return httpx.get(f"{GATEWAY}/relay/routing", headers={"Authorization": f"Bearer {stack.token(user)}"}, timeout=30)


def test_e14_only_an_admin_sets_the_routing(stack: Stack) -> None:
    assert _routing(stack, "low-a").status_code == 403
    assert stack.put("low-a", "/relay/routing", {"mode": "on"}).status_code == 403
    assert stack.put("owner-a", "/relay/routing", {"mode": "sideways"}).status_code == 422


def test_e14_shadow_asks_every_node_and_measures(stack: Stack, crowd: None) -> None:
    # Org b, beside the crowd: a session is measured only when the route left out a node it asked
    # (RouterDO), and a lone profiled node is always chosen. More nodes than the router's budget
    # make it choose. (The Python aligner sent no centroids for a corpus this small, so a lone
    # node was never chosen; the Rust node profiles any corpus.)
    assert stack.put("owner-b", "/relay/routing", {"mode": "shadow"}).status_code == 200
    try:
        before = _routing(stack, "owner-b").json()["sessions"]

        def measured() -> bool:
            # Told through an outbox, so the first question may run before the router knows.
            answer = stack.ask("owner-b", QUESTION)
            assert answer.done is not None, answer.frames
            assert answer.done["sources"], "shadow must not narrow what is searched"
            return _routing(stack, "owner-b").json()["sessions"] > before

        _wait_for(measured, "a shadow question to reach the gate", 90, 3)
        assert _routing(stack, "owner-b").json()["recall"] is not None
    finally:
        assert stack.put("owner-b", "/relay/routing", {"mode": "off"}).status_code == 200


def test_e14_a_node_says_what_it_holds_only_up_to_the_askers_level(stack: Stack) -> None:
    def files(user: str) -> dict[str, int]:
        response = httpx.get(f"{GATEWAY}/relay/nodes/laptop/summary", headers={"Authorization": f"Bearer {stack.token(user)}"}, timeout=30)
        assert response.status_code == 200, response.text
        return response.json()["files"]

    _wait_for(lambda: sum(files("owner-a").values()) > 0, "the node's file counts", 120, 3)
    assert sum(files("low-a").values()) < sum(files("owner-a").values())


# More than the router's budget of 8, so it has to choose.
_OTHER_NODES = 14
_DIMENSION = 384


def _centroid(rng: np.random.Generator) -> str:
    vector = rng.normal(size=_DIMENSION)
    raw = np.clip(np.rint(vector / np.linalg.norm(vector) * 127), -127, 127).astype(np.int8).tobytes()
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


async def _node(token: str, frame: str, stop: asyncio.Event) -> None:
    """A node about something else: it says so in a real profile frame, and answers every retrieval with nothing."""
    async with websockets.connect(f"{GATEWAY_WS}/relay/aligner", subprotocols=[token], open_timeout=30) as ws:
        await ws.send(frame)
        while not stop.is_set():
            try:
                message = json.loads(await asyncio.wait_for(ws.recv(), 1))
            except TimeoutError:
                continue
            if message.get("type") == "retrieve":
                await ws.send(json.dumps({"v": 2, "type": "retrieve_response", "request_id": message["request_id"], "ok": True, "results": [], "source_names": []}))


@pytest.fixture(scope="module")
def crowd(stack: Stack) -> Iterator[None]:
    """Org b with other nodes online beside its real aligner, each with a profile of its own."""
    rng = np.random.default_rng(14)
    org = stack.orgs["b"]
    owner = stack.token("owner-b")
    devices: list[tuple[str, Any]] = []
    frames: list[str] = []
    for i in range(_OTHER_NODES):
        email = f"crowd-{i}@e2e.example"
        person = _post("/auth/register", email=email, password=PASSWORD)["token"]
        add_member(owner, email, "user", "ZZ")
        reg, device = register_node(person, f"crowd-{i}")
        devices.append((reg["node_id"], device))
        frames.append(json.dumps({
            "type": "node_profile", "v": 2, "model": "BAAI/bge-small-en-v1.5", "dimension": _DIMENSION,
            "bands": [{"lo": "A", "hi": "A", "centroids": [_centroid(rng)]}],
        }))
    # Signed now: a connect token lasts a minute, and registering them took longer.
    tokens = [node_connect.sign(device, node_id=node_id, org_id=org) for node_id, device in devices]
    stop = asyncio.Event()
    loop = asyncio.new_event_loop()

    async def run() -> None:
        await asyncio.gather(*(_node(t, f, stop) for t, f in zip(tokens, frames, strict=True)))

    thread = threading.Thread(target=lambda: loop.run_until_complete(run()), daemon=True)
    thread.start()
    yield
    loop.call_soon_threadsafe(stop.set)
    thread.join(10)


@pytest.mark.real_llm
def test_e14_a_real_profile_makes_the_whole_journey_and_picks_its_node(stack: Stack, crowd: None) -> None:
    """Aligner to NodeDO to RouterDO, then a real embedded question choosing that node over the others."""
    assert stack.put("owner-b", "/relay/routing", {"mode": "shadow"}).status_code == 200
    try:
        # The real aligner's and the crowd's: nothing reached the router but through NodeDO.
        _wait_for(lambda: _routing(stack, "owner-b").json()["profiled"] > _OTHER_NODES, "the real node's profile to reach the router", 420, 5)
        real = stack.nodes["b"]
        for question in ROUTING_QUESTIONS:
            stack.ask("owner-b", question, timeout=240)
        time.sleep(2)
        routed = [json.loads(m) for m in re.findall(r'\{"event":"query_routed".*\}', stack.logs("workers"))]
        routed = [r for r in routed if r["eligible"] > _OTHER_NODES][-len(ROUTING_QUESTIONS):]
        assert len(routed) == len(ROUTING_QUESTIONS), routed
        for r in routed:
            assert r["asked"] == r["eligible"], "shadow asks every node"
            chosen = r["chosen"].split(",")
            assert real in chosen, r
            assert len(chosen) < r["eligible"], "with this many nodes the router must choose"
    finally:
        assert stack.put("owner-b", "/relay/routing", {"mode": "off"}).status_code == 200
