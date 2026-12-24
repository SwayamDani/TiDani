"""Grant verification refuses everything except a grant for this node, this org, now."""

from __future__ import annotations

import base64
import json
import time
import uuid

import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

from swarm_contracts import Clearance
from swarm_contracts.grants import (
    GrantError,
    UnknownKeyError,
    keys_from_jwks,
    new_claims,
    public_jwk,
    sign_grant,
    verify_grant,
)

ISSUER = "swarm-server"
ORG = str(uuid.uuid4())
OTHER_ORG = str(uuid.uuid4())
NODE = str(uuid.uuid4())
OTHER_NODE = str(uuid.uuid4())
USER = str(uuid.uuid4())
SESSION = str(uuid.uuid4())
KEY = Ed25519PrivateKey.generate()
KEYS = {"k1": KEY.public_key()}


def _grant(
    *,
    level: str = "M",
    node: str = NODE,
    org: str = ORG,
    issuer: str = ISSUER,
    lifetime: int = 120,
    now: int | None = None,
    key: Ed25519PrivateKey = KEY,
    kid: str = "k1",
) -> str:
    claims = new_claims(
        issuer=issuer,
        node_id=node,
        org_id=org,
        user_id=USER,
        level=Clearance(level),
        session_id=SESSION,
        lifetime_seconds=lifetime,
        now=now,
    )
    return sign_grant(claims, key, kid)


def _verify(token: str, *, floor: str = "A") -> object:
    return verify_grant(token, keys=KEYS, issuer=ISSUER, node_id=NODE, org_id=ORG, floor=Clearance(floor))


def test_a_valid_grant_is_accepted() -> None:
    claims = verify_grant(
        _grant(level="ZA"), keys=KEYS, issuer=ISSUER, node_id=NODE, org_id=ORG, floor=Clearance("B")
    )
    assert claims.lvl == Clearance("ZA")
    assert claims.sub == USER
    assert claims.sid == SESSION


def test_a_grant_for_another_node_is_refused() -> None:
    with pytest.raises(GrantError):
        _verify(_grant(node=OTHER_NODE))


def test_a_grant_for_another_org_is_refused() -> None:
    with pytest.raises(GrantError):
        _verify(_grant(org=OTHER_ORG))


def test_a_grant_from_another_issuer_is_refused() -> None:
    with pytest.raises(GrantError):
        _verify(_grant(issuer="someone-else"))


def test_an_expired_grant_is_refused() -> None:
    with pytest.raises(GrantError):
        _verify(_grant(now=int(time.time()) - 3600, lifetime=60))


def test_a_grant_from_the_future_is_refused() -> None:
    with pytest.raises(GrantError):
        _verify(_grant(now=int(time.time()) + 3600))


def test_a_grant_below_the_node_floor_is_refused() -> None:
    with pytest.raises(GrantError, match="floor"):
        _verify(_grant(level="B"), floor="C")


def test_an_unknown_key_id_asks_for_a_refresh() -> None:
    with pytest.raises(UnknownKeyError):
        _verify(_grant(kid="k2"))


def test_a_grant_signed_by_another_key_is_refused() -> None:
    with pytest.raises(GrantError):
        _verify(_grant(key=Ed25519PrivateKey.generate()))


def test_a_tampered_level_is_refused() -> None:
    header, payload, signature = _grant(level="B").split(".")
    claims = json.loads(base64.urlsafe_b64decode(payload + "=="))
    claims["lvl"] = "ZZ"
    forged = base64.urlsafe_b64encode(json.dumps(claims).encode()).rstrip(b"=").decode()
    with pytest.raises(GrantError):
        _verify(f"{header}.{forged}.{signature}")


def test_hs256_signed_with_the_public_key_is_refused() -> None:
    """The classic algorithm-confusion attack: the public key used as an HMAC secret."""
    public_bytes = KEY.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
    claims = new_claims(
        issuer=ISSUER, node_id=NODE, org_id=ORG, user_id=USER, level=Clearance("ZZ"),
        session_id=SESSION, lifetime_seconds=60,
    )
    token = jwt.encode(claims.model_dump(mode="json"), public_bytes, algorithm="HS256", headers={"kid": "k1"})
    with pytest.raises(GrantError, match="algorithm"):
        _verify(token)


def test_alg_none_is_refused() -> None:
    claims = new_claims(
        issuer=ISSUER, node_id=NODE, org_id=ORG, user_id=USER, level=Clearance("ZZ"),
        session_id=SESSION, lifetime_seconds=60,
    )
    header = base64.urlsafe_b64encode(b'{"alg":"none","kid":"k1"}').rstrip(b"=").decode()
    body = base64.urlsafe_b64encode(claims.model_dump_json().encode()).rstrip(b"=").decode()
    with pytest.raises(GrantError):
        _verify(f"{header}.{body}.")


def test_garbage_is_refused() -> None:
    with pytest.raises(GrantError):
        _verify("not-a-token")


def test_a_malformed_level_is_refused() -> None:
    claims = new_claims(
        issuer=ISSUER, node_id=NODE, org_id=ORG, user_id=USER, level=Clearance("B"),
        session_id=SESSION, lifetime_seconds=60,
    ).model_dump(mode="json")
    claims["lvl"] = "ZZZ"
    token = jwt.encode(claims, KEY, algorithm="EdDSA", headers={"kid": "k1"})
    with pytest.raises(GrantError):
        _verify(token)


def test_jwks_round_trip() -> None:
    jwks = {"keys": [public_jwk("k1", KEY.public_key()), {"kty": "RSA", "kid": "ignored"}]}
    keys = keys_from_jwks(json.loads(json.dumps(jwks)))
    assert set(keys) == {"k1"}
    claims = verify_grant(_grant(), keys=keys, issuer=ISSUER, node_id=NODE, org_id=ORG, floor=Clearance("A"))
    assert claims.aud == NODE
