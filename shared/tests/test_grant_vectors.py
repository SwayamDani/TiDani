"""Grants against ``data/vectors/grants.json``, which the TypeScript verifier passes too."""

from __future__ import annotations

from typing import Any

import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from swarm_contracts import Clearance
from swarm_contracts.data import vectors
from swarm_contracts.grants import (
    GrantClaims,
    GrantError,
    UnknownKeyError,
    keys_from_jwks,
    public_jwk,
    sign_grant,
    verify_grant,
)

V = vectors("grants")
CTX = V["verify"]["context"]


def _private(kid: str) -> Ed25519PrivateKey:
    return Ed25519PrivateKey.from_private_bytes(bytes.fromhex(V["keys"][kid]["seed"]))


@pytest.mark.parametrize("kid", sorted(V["keys"]))
def test_published_jwk(kid: str) -> None:
    assert public_jwk(kid, _private(kid).public_key()) == V["keys"][kid]["jwk"]


@pytest.mark.parametrize("case", V["sign"], ids=lambda c: c["name"])
def test_sign(case: dict[str, Any]) -> None:
    claims = GrantClaims.model_validate(case["claims"])
    assert sign_grant(claims, _private(case["kid"]), case["kid"]) == case["token"]


def _outcome(token: str, floor: str) -> tuple[str, dict[str, Any] | None]:
    try:
        claims = verify_grant(
            token,
            keys=keys_from_jwks(V["jwks"]),
            issuer=CTX["issuer"],
            node_id=CTX["node_id"],
            org_id=CTX["org_id"],
            floor=Clearance(floor),
            leeway_seconds=CTX["leeway_seconds"],
        )
    except UnknownKeyError:
        return "unknown_key", None
    except GrantError:
        return "refused", None
    return "ok", claims.model_dump(mode="json")


@pytest.mark.parametrize("case", V["verify"]["cases"], ids=lambda c: c["name"])
def test_verify(case: dict[str, Any]) -> None:
    assert _outcome(case["token"], case.get("floor", CTX["floor"])) == (case["outcome"], case.get("claims"))


@pytest.mark.parametrize("case", V["jwks_parse"], ids=lambda c: c["name"])
def test_jwks_parse(case: dict[str, Any]) -> None:
    assert sorted(keys_from_jwks(case["jwks"])) == case["kids"]
