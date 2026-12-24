"""node_profile v3, routing_key, filter keys and Bloom probing against data/vectors/routing.json.

The TypeScript twin is cloud/packages/contracts/test/routing.test.ts.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import json
from importlib import resources
from typing import Any

import pytest
from pydantic import TypeAdapter, ValidationError

from swarm_contracts.routing import (
    FILTER_KEY_LABEL,
    NodeProfileV3,
    RoutingKey,
    bloom_contains,
    filter_key,
)


def _vectors() -> dict[str, Any]:
    text = resources.files("swarm_contracts").joinpath("data", "vectors", "routing.json").read_text(encoding="utf-8")
    data: dict[str, Any] = json.loads(text)
    return data


_V = _vectors()
_ADAPTERS: dict[str, TypeAdapter[Any]] = {
    "node-routing-v3/node_profile_v3": TypeAdapter(NodeProfileV3),
    "node-routing-v3/routing_key": TypeAdapter(RoutingKey),
}


def _unb64(text: str) -> bytes:
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def _build(key: bytes, terms: list[str], m: int, k: int) -> bytes:
    """Rebuilds the Bloom wire bytes, written separately from the generator and the module."""
    body = bytearray((m + 7) // 8)
    for term in terms:
        digest = hmac.new(key, term.encode(), hashlib.sha256).digest()
        h1 = int.from_bytes(digest[:8], "big")
        h2 = int.from_bytes(digest[8:16], "big") | 1
        for i in range(k):
            bit = ((h1 + i * h2) % (1 << 64)) % m
            body[bit // 8] |= 1 << (bit % 8)
    return bytes([1, k]) + m.to_bytes(4, "little") + bytes(body)


def test_label() -> None:
    assert FILTER_KEY_LABEL == "swarm-routing-filter/v1"


@pytest.mark.parametrize("case", _V["cases"], ids=[c["name"] for c in _V["cases"]])
def test_frame(case: dict[str, Any]) -> None:
    adapter = _ADAPTERS[case["schema"]]
    raw = json.dumps(case["frame"])
    if case["valid"]:
        assert adapter.dump_python(adapter.validate_json(raw), mode="json") == case["parsed"]
    else:
        with pytest.raises(ValidationError):
            adapter.validate_json(raw)


def test_vectors_cover_enough() -> None:
    assert len(_V["filter_keys"]) >= 4
    assert len(_V["filters"]) >= 3
    assert {f["kind"] for f in _V["filter_keys"]} == {"terms", "names"}


@pytest.mark.parametrize("v", _V["filter_keys"], ids=lambda v: f"{v['kind']}-{v['lo']}-{v['hi']}-{v['routing_key_hex'][:4]}")
def test_filter_key(v: dict[str, Any]) -> None:
    assert filter_key(bytes.fromhex(v["routing_key_hex"]), v["kind"], v["lo"], v["hi"]).hex() == v["filter_key_hex"]


def test_filter_key_rejects_unknown_kind() -> None:
    with pytest.raises(ValueError):
        filter_key(bytes(32), "other", "A", "B")


@pytest.mark.parametrize("v", _V["filters"], ids=lambda v: f"{v['kind']}-m{v['m']}-k{v['k']}")
def test_filter(v: dict[str, Any]) -> None:
    key = filter_key(bytes.fromhex(v["routing_key_hex"]), v["kind"], v["lo"], v["hi"])
    bits = _unb64(v["bits"])
    assert _build(key, v["terms"], v["m"], v["k"]) == bits
    assert v["absent"]
    for term in v["terms"]:
        assert bloom_contains(bits, key, term)
    for term in v["absent"]:
        assert not bloom_contains(bits, key, term)

    # Another routing key (or another band) gives a different filter, and reads this one as
    # holding none of the terms at m >= 1024 (a 64-bit filter may collide, so only the bits differ there).
    other = filter_key(bytes([0x5A]) * 32, v["kind"], v["lo"], v["hi"])
    assert _build(other, v["terms"], v["m"], v["k"]) != bits
    if v["m"] >= 1024:
        assert not any(bloom_contains(bits, other, t) for t in v["terms"])


def test_bloom_contains_rejects_malformed() -> None:
    with pytest.raises(ValueError):
        bloom_contains(b"\x01\x03", bytes(32), "x")
    with pytest.raises(ValueError):
        bloom_contains(b"\x02\x03\x40\x00\x00\x00" + bytes(8), bytes(32), "x")
