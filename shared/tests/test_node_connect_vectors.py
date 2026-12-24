"""Connect tokens against ``data/vectors/node_connect.json``, which the TypeScript verifier passes too."""

from __future__ import annotations

from typing import Any

import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from swarm_contracts import node_connect as nc
from swarm_contracts.data import vectors

V = vectors("node_connect")
CTX = V["verify"]["context"]


def _private(name: str) -> Ed25519PrivateKey:
    return Ed25519PrivateKey.from_private_bytes(bytes.fromhex(V["keys"][name]["seed"]))


@pytest.mark.parametrize("name", sorted(V["keys"]))
def test_public_key_wire_form(name: str) -> None:
    public = _private(name).public_key()
    assert nc.encode_public_key(public) == V["keys"][name]["public"]
    assert nc.encode_public_key(nc.decode_public_key(V["keys"][name]["public"])) == V["keys"][name]["public"]


@pytest.mark.parametrize("case", V["public_keys_invalid"], ids=lambda c: c["name"])
def test_public_key_wire_form_refused(case: dict[str, Any]) -> None:
    with pytest.raises(ValueError):
        nc.decode_public_key(case["public"])


def test_sign_matches_the_first_case() -> None:
    ok = V["verify"]["cases"][0]
    claims = ok["claims"]
    token = nc.sign(_private(V["verify"]["key"]), node_id=claims["sub"], org_id=claims["org"],
                    now=claims["iat"], jti=claims["jti"])
    assert token == ok["token"]


def _outcome(token: str) -> tuple[str, dict[str, Any] | int | None]:
    try:
        claims = nc.verify(
            token, public_key=_private(V["verify"]["key"]).public_key(),
            node_id=CTX["node_id"], org_id=CTX["org_id"], now=CTX["now"], leeway_seconds=CTX["leeway_seconds"],
        )
    except nc.ClockSkewError as exc:
        return "clock_skew", exc.skew_seconds
    except nc.ConnectError:
        return "refused", None
    return "ok", claims.model_dump(mode="json")


@pytest.mark.parametrize("case", V["verify"]["cases"], ids=lambda c: c["name"])
def test_verify(case: dict[str, Any]) -> None:
    assert _outcome(case["token"]) == (case["outcome"], case.get("claims", case.get("skew_seconds")))


@pytest.mark.parametrize("case", V["verify"]["cases"], ids=lambda c: c["name"])
def test_peek(case: dict[str, Any]) -> None:
    found = nc.peek(case["token"])
    assert (None if found is None else {"node_id": found.node_id, "org_id": found.org_id}) == case["peek"]


def test_replay() -> None:
    cache = nc.ReplayCache(leeway_seconds=V["replay"]["leeway_seconds"])
    public = _private(V["replay"]["key"]).public_key()
    for step in V["replay"]["steps"]:
        claims = nc.verify(step["token"], public_key=public, node_id=CTX["node_id"], org_id=CTX["org_id"],
                           now=step["now"], leeway_seconds=V["replay"]["leeway_seconds"])
        assert cache.first_use(claims, now=step["now"]) is step["first_use"], step["name"]


def test_the_cache_forgets_a_jti_once_its_token_could_not_pass_anyway() -> None:
    cache = nc.ReplayCache(leeway_seconds=10)
    claims = nc.ConnectClaims(aud=nc.AUDIENCE, sub=CTX["node_id"], org=CTX["org_id"], jti="a" * 32, iat=0, exp=60)
    assert cache.first_use(claims, now=0)
    assert not cache.first_use(claims, now=69)
    other = claims.model_copy(update={"jti": "b" * 32})
    assert cache.first_use(other, now=70)
    assert len(cache) == 1


def test_a_full_cache_refuses_rather_than_forgets() -> None:
    cache = nc.ReplayCache(capacity=2)
    base = nc.ConnectClaims(aud=nc.AUDIENCE, sub=CTX["node_id"], org=CTX["org_id"], jti="a" * 32, iat=0, exp=60)
    assert cache.first_use(base, now=0)
    assert cache.first_use(base.model_copy(update={"jti": "b" * 32}), now=0)
    assert not cache.first_use(base.model_copy(update={"jti": "c" * 32}), now=0)


@pytest.mark.parametrize("case", V["clock_skew_refusals"], ids=lambda c: str(c["skew_seconds"]))
def test_clock_skew_refusal(case: dict[str, Any]) -> None:
    assert nc.clock_skew_refusal(case["skew_seconds"], case["server_time"]) == case["body"]


@pytest.mark.parametrize("case", V["api"]["cases"], ids=lambda c: c["name"])
def test_audiences(case: dict[str, Any]) -> None:
    for audience, expected in ((nc.API_AUDIENCE, case["api"]), (nc.AUDIENCE, case["connect"])):
        try:
            nc.verify(case["token"], public_key=_private(V["verify"]["key"]).public_key(), node_id=CTX["node_id"],
                      org_id=CTX["org_id"], now=CTX["now"], leeway_seconds=CTX["leeway_seconds"], audience=audience)
            got = "ok"
        except nc.ConnectError:
            got = "refused"
        assert got == expected, audience


def test_api_audience_is_the_vectors() -> None:
    assert V["api"]["audience"] == nc.API_AUDIENCE
