"""Grants: the signed statement that lets one user read one node at one level.

The server is the only issuer. It holds the Ed25519 private keys and signs one
grant per (session, node) at session start; the orchestrator forwards grants
without being able to read or forge them; the aligner verifies each one against
the server's published public keys before it filters anything. See
REMEDIATION_PLAN.md §3.3.

Verification is deliberately narrow: ``EdDSA`` is the only accepted algorithm
(so an HS256 token signed with the public key as an HMAC secret, or an
``alg: none`` token, is refused), the key is looked up by ``kid``, and the
audience, org and expiry are all checked before the level is believed.
"""

from __future__ import annotations

import time
import uuid
from collections.abc import Mapping
from typing import Any

import jwt
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from jwt.algorithms import OKPAlgorithm
from pydantic import BaseModel, ConfigDict, ValidationError

from swarm_contracts.clearance import Clearance
from swarm_contracts.ids import NodeIdField, OrgIdField, SessionIdField, UserIdField

ALGORITHM = "EdDSA"
DEFAULT_LEEWAY_SECONDS = 10


class GrantError(Exception):
    """A grant was refused. The message is safe to log; never send it to a client."""


class UnknownKeyError(GrantError):
    """The grant names a ``kid`` this verifier doesn't have. Refresh the key set and retry once."""


class GrantClaims(BaseModel):
    """The claims inside a grant."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    iss: str
    aud: NodeIdField
    org: OrgIdField
    sub: UserIdField
    lvl: Clearance
    sid: SessionIdField
    jti: str
    iat: int
    nbf: int
    exp: int


def new_claims(
    *,
    issuer: str,
    node_id: str,
    org_id: str,
    user_id: str,
    level: Clearance,
    session_id: str,
    lifetime_seconds: int,
    now: int | None = None,
) -> GrantClaims:
    """Build the claims for one grant, valid from now for ``lifetime_seconds``."""
    issued = int(time.time()) if now is None else now
    return GrantClaims.model_validate(
        {
            "iss": issuer,
            "aud": node_id,
            "org": org_id,
            "sub": user_id,
            "lvl": level,
            "sid": session_id,
            "jti": uuid.uuid4().hex,
            "iat": issued,
            "nbf": issued,
            "exp": issued + lifetime_seconds,
        }
    )


def sign_grant(claims: GrantClaims, private_key: Ed25519PrivateKey, kid: str) -> str:
    """Encode and sign a grant. Only the server calls this."""
    return jwt.encode(claims.model_dump(mode="json"), private_key, algorithm=ALGORITHM, headers={"kid": kid})


def verify_grant(
    token: str,
    *,
    keys: Mapping[str, Ed25519PublicKey],
    issuer: str,
    node_id: str,
    org_id: str,
    floor: Clearance,
    leeway_seconds: int = DEFAULT_LEEWAY_SECONDS,
) -> GrantClaims:
    """Verify a grant for this node and return its claims.

    Args:
        token: The encoded grant.
        keys: The issuer's public keys by ``kid``.
        issuer: The expected ``iss``.
        node_id: This node's id; must equal ``aud``.
        org_id: This node's org; must equal ``org``.
        floor: This node's minimum clearance; a grant below it is refused.
        leeway_seconds: Clock skew tolerated on ``nbf`` / ``exp``.

    Raises:
        UnknownKeyError: The ``kid`` is not in ``keys``.
        GrantError: For any other reason the grant must not be honoured.
    """
    try:
        header = jwt.get_unverified_header(token)
    except jwt.InvalidTokenError as exc:
        raise GrantError(f"malformed grant: {exc}") from exc
    if header.get("alg") != ALGORITHM:
        raise GrantError(f"refused algorithm {header.get('alg')!r}")
    kid = header.get("kid")
    if not isinstance(kid, str) or not kid:
        raise GrantError("grant has no key id")
    key = keys.get(kid)
    if key is None:
        raise UnknownKeyError(f"unknown key id {kid!r}")

    try:
        raw: dict[str, Any] = jwt.decode(
            token,
            key,
            algorithms=[ALGORITHM],
            audience=node_id,
            issuer=issuer,
            leeway=leeway_seconds,
            options={"require": ["iss", "aud", "exp", "nbf", "iat", "sub"], "verify_iat": False},
        )
    except jwt.InvalidTokenError as exc:
        raise GrantError(f"invalid grant: {type(exc).__name__}: {exc}") from exc

    try:
        claims = GrantClaims.model_validate(raw)
    except ValidationError as exc:
        raise GrantError(f"grant claims are malformed: {exc.error_count()} error(s)") from exc

    if claims.org != org_id:
        raise GrantError("grant is for another org")
    if claims.lvl < floor:
        raise GrantError(f"grant level {claims.lvl} is below this node's floor {floor}")
    return claims


def public_jwk(kid: str, public_key: Ed25519PublicKey) -> dict[str, Any]:
    """The JWK form of a public key, for the server's JWKS endpoint."""
    jwk: dict[str, Any] = OKPAlgorithm.to_jwk(public_key, as_dict=True)
    return {**jwk, "kid": kid, "alg": ALGORITHM, "use": "sig"}


def keys_from_jwks(jwks: Mapping[str, Any]) -> dict[str, Ed25519PublicKey]:
    """Parse a JWKS document into ``{kid: public key}``, skipping anything that isn't an Ed25519 signing key."""
    out: dict[str, Ed25519PublicKey] = {}
    for entry in jwks.get("keys", []):
        if not isinstance(entry, Mapping):
            continue
        if entry.get("kty") != "OKP" or entry.get("crv") != "Ed25519" or entry.get("alg", ALGORITHM) != ALGORITHM:
            continue
        kid = entry.get("kid")
        if not isinstance(kid, str) or not kid:
            continue
        key = OKPAlgorithm.from_jwk(dict(entry))
        if isinstance(key, Ed25519PublicKey):
            out[kid] = key
    return out
