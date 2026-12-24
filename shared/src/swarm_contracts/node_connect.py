"""Connect tokens: how a node proves it is itself when it dials the relay (RFC 0001 §9.2).

At registration the desktop app generates an Ed25519 keypair for the node. The
private key stays in the OS keychain; the server stores only the public key.
Every connect, the aligner signs a fresh token with that key and sends it as
the WebSocket subprotocol, where the node's bearer token used to go:

* header ``{"alg": "EdDSA", "typ": "swarm-node-connect+jwt"}``;
* claims ``aud`` (:data:`AUDIENCE`), ``sub`` (the node id), ``org``, ``jti``,
  ``iat`` and ``exp``, at most :data:`MAX_LIFETIME_SECONDS` apart.

The server reads ``sub`` and ``org`` unverified (:func:`peek`) only to find the
public key, then verifies everything against it (:func:`verify`) and refuses a
``jti`` it has already seen within its lifetime (:class:`ReplayCache`). A
captured token is good for one connect within a minute; a leaked database
gives nothing to sign with.

The ``typ`` is what tells a connect token from a bearer token during the
transition, when the server accepts both. Pinned to
``data/vectors/node_connect.json``, which ``@swarm/crypto`` passes too.
"""

from __future__ import annotations

import base64
import binascii
import time
import uuid
from collections import OrderedDict
from dataclasses import dataclass
from typing import Annotated, Any

import jwt
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from pydantic import BaseModel, BeforeValidator, ConfigDict, Field, ValidationError

from swarm_contracts.ids import NodeId, NodeIdField, OrgId, OrgIdField

ALGORITHM = "EdDSA"
TYPE = "swarm-node-connect+jwt"
# A constant, not the relay's host name: the server sees its own host differently
# behind the gateway, and a node's key is registered with one environment only.
AUDIENCE = "swarm-relay-aligner"
# A node's HTTP calls (its rules, its Drive files, the app's check of its registration) carry
# a token like a connect token, signed the same way, for this audience instead: the node's
# bearer token is gone (RFC 0001 plan §7). One per request; NodeDO refuses a jti reused.
API_AUDIENCE = "swarm-node-api"
MAX_LIFETIME_SECONDS = 60
DEFAULT_LEEWAY_SECONDS = 10


class ConnectError(Exception):
    """A connect token was refused. The message is safe to log; never send it to a client."""


class ClockSkewError(ConnectError):
    """A correctly signed connect token whose times are outside the leeway: the device's clock is off.

    Raised only once the signature has passed, so it is never news to anyone
    but the device's owner. ``skew_seconds`` is the device's clock minus the
    server's, as the token's ``iat`` shows it: positive when the device is ahead.
    """

    def __init__(self, skew_seconds: int) -> None:
        direction = "ahead of" if skew_seconds > 0 else "behind"
        super().__init__(f"the device's clock is {abs(skew_seconds)} s {direction} the server's")
        self.skew_seconds = skew_seconds


def _whole_seconds(value: object) -> object:
    """A whole number of seconds, written as an integer or as a float with no fraction.

    JSON has one number type: JavaScript reads ``60.0`` as 60, so it is accepted
    here too, while ``60.5``, ``"60"`` and ``true`` are refused in both.
    """
    if isinstance(value, float) and value.is_integer():
        return int(value)
    return value


Seconds = Annotated[int, BeforeValidator(_whole_seconds)]


class ConnectClaims(BaseModel):
    """The claims inside a connect token.

    Strict, so a type pydantic would otherwise coerce (``"60"`` for 60) is
    refused here exactly as the TypeScript verifier refuses it.
    """

    model_config = ConfigDict(frozen=True, extra="forbid", strict=True)

    aud: str
    sub: NodeIdField
    org: OrgIdField
    jti: Annotated[str, Field(min_length=16, max_length=128)]
    iat: Seconds
    exp: Seconds


@dataclass(frozen=True)
class ConnectIdentity:
    """Who a connect token claims to be, before anything about it is verified."""

    node_id: str
    org_id: str


def encode_public_key(key: Ed25519PublicKey) -> str:
    """The wire form of a device public key: its 32 raw bytes, base64url without padding (a JWK's ``x``)."""
    raw = key.public_bytes(Encoding.Raw, PublicFormat.Raw)
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii")


def decode_public_key(text: str) -> Ed25519PublicKey:
    """Parse :func:`encode_public_key`'s output. Raises ``ValueError`` for anything else."""
    if not isinstance(text, str) or len(text) != 43:
        raise ValueError("a device public key is 43 base64url characters")
    try:
        raw = base64.urlsafe_b64decode(text + "=")
    except (binascii.Error, ValueError) as exc:
        raise ValueError("a device public key is base64url") from exc
    if len(raw) != 32 or encode_public_key(Ed25519PublicKey.from_public_bytes(raw)) != text:
        raise ValueError("a device public key is 32 bytes, canonically encoded")
    return Ed25519PublicKey.from_public_bytes(raw)


def sign(
    private_key: Ed25519PrivateKey,
    *,
    node_id: str,
    org_id: str,
    now: int | None = None,
    lifetime_seconds: int = MAX_LIFETIME_SECONDS,
    jti: str | None = None,
    audience: str = AUDIENCE,
) -> str:
    """A connect token for this node (or, with :data:`API_AUDIENCE`, an API call's), valid from now for ``lifetime_seconds``. Only the node calls this."""
    issued = int(time.time()) if now is None else now
    claims = ConnectClaims(
        aud=audience, sub=NodeId(node_id), org=OrgId(org_id), jti=jti or uuid.uuid4().hex,
        iat=issued, exp=issued + lifetime_seconds,
    )
    return jwt.encode(claims.model_dump(mode="json"), private_key, algorithm=ALGORITHM, headers={"typ": TYPE})


def peek(token: str) -> ConnectIdentity | None:
    """The node a connect token names, unverified; None if ``token`` is not a connect token.

    Only for finding the public key to verify it with. Nothing read here is
    believed until :func:`verify` has passed.
    """
    try:
        if jwt.get_unverified_header(token).get("typ") != TYPE:
            return None
        raw: dict[str, Any] = jwt.decode(token, options={"verify_signature": False})
    except jwt.InvalidTokenError:
        return None
    node_id, org_id = raw.get("sub"), raw.get("org")
    if not isinstance(node_id, str) or not isinstance(org_id, str) or not node_id or not org_id:
        return None
    return ConnectIdentity(node_id=node_id, org_id=org_id)


def verify(
    token: str,
    *,
    public_key: Ed25519PublicKey,
    node_id: str,
    org_id: str,
    now: int | None = None,
    leeway_seconds: int = DEFAULT_LEEWAY_SECONDS,
    audience: str = AUDIENCE,
) -> ConnectClaims:
    """Verify a connect token (or an API call's, for ``audience``) from ``node_id`` in ``org_id``, signed by its device key.

    Does not check the ``jti`` for reuse; that needs state (:class:`ReplayCache`).

    Raises:
        ClockSkewError: The token is good but for its times: the device's clock is off.
        ConnectError: For any other reason the token must not be honoured.
    """
    try:
        header = jwt.get_unverified_header(token)
    except jwt.InvalidTokenError as exc:
        raise ConnectError(f"malformed connect token: {exc}") from exc
    if header.get("alg") != ALGORITHM:
        raise ConnectError(f"refused algorithm {header.get('alg')!r}")
    if header.get("typ") != TYPE:
        raise ConnectError("not a connect token")
    try:
        raw: dict[str, Any] = jwt.decode(
            token, public_key, algorithms=[ALGORITHM], audience=audience,
            options={"require": ["aud", "sub", "exp", "iat", "jti"], "verify_exp": False, "verify_iat": False},
        )
    except jwt.InvalidTokenError as exc:
        raise ConnectError(f"invalid connect token: {type(exc).__name__}") from exc
    # The ids as written, not as parsed: a UUID in another spelling (upper case,
    # no hyphens) is refused rather than canonicalised into a match.
    if raw.get("sub") != node_id or raw.get("org") != org_id:
        raise ConnectError("connect token names another node")
    try:
        claims = ConnectClaims.model_validate(raw)
    except ValidationError as exc:
        raise ConnectError(f"connect token claims are malformed: {exc.error_count()} error(s)") from exc
    current = int(time.time()) if now is None else now
    if not 0 < claims.exp - claims.iat <= MAX_LIFETIME_SECONDS:
        raise ConnectError(f"connect token lifetime must be 1 to {MAX_LIFETIME_SECONDS} s")
    # The device made this token just now, so its iat is the device's clock.
    if claims.iat > current + leeway_seconds or claims.exp <= current - leeway_seconds:
        raise ClockSkewError(claims.iat - current)
    return claims


CLOCK_SKEW = "clock_skew"
# A connect refused for the device's clock is answered with this status and
# clock_skew_refusal()'s body, not 403: the node may connect once its clock is
# right, so it must keep trying rather than give up its registration.
CLOCK_SKEW_STATUS = 400


def _duration(seconds: int) -> str:
    """Seconds as a person reads them, rounded half up in integers (as the TypeScript twin does)."""
    seconds = abs(seconds)
    if seconds < 120:
        return f"{seconds} seconds"
    if seconds < 2 * 3600:
        return f"{(seconds + 30) // 60} minutes"
    if seconds < 2 * 86400:
        return f"{(seconds + 1800) // 3600} hours"
    return f"{(seconds + 43200) // 86400} days"


def clock_skew_refusal(skew_seconds: int, server_time: int) -> dict[str, Any]:
    """The body of a connect refused for the device's clock, for whoever shows it to the person.

    ``code`` is what a client branches on; ``detail`` is a sentence it may show
    as is; ``skew_seconds`` (device minus server, positive when ahead) and
    ``server_time`` (Unix seconds) let it say more.
    """
    direction = "ahead" if skew_seconds > 0 else "behind"
    return {
        "code": CLOCK_SKEW,
        "detail": (
            f"This computer's clock is {_duration(skew_seconds)} {direction}. Set the date and time "
            "to update automatically, and Swarm will reconnect on its own."
        ),
        "skew_seconds": skew_seconds,
        "server_time": server_time,
    }


class ReplayCache:
    """The ``jti`` of every connect token honoured within its lifetime.

    An entry lives until its token's ``exp`` plus the leeway, after which the
    token would be refused as expired anyway, so the cache holds at most the
    connects of about ``MAX_LIFETIME_SECONDS + 2 * leeway`` seconds. Past
    ``capacity`` it refuses rather than forgets: a full cache must not make a
    replay pass.
    """

    def __init__(self, *, leeway_seconds: int = DEFAULT_LEEWAY_SECONDS, capacity: int = 100_000) -> None:
        self._leeway = leeway_seconds
        self._capacity = capacity
        # In insertion order, which is nearly expiry order: pruning pops from the
        # front until an entry is still live, so it is cheap during a reconnect
        # storm. An entry stuck behind a longer-lived one is kept a little
        # longer than needed, which only ever errs toward refusing.
        self._seen: OrderedDict[str, int] = OrderedDict()

    def first_use(self, claims: ConnectClaims, now: int | None = None) -> bool:
        """Record ``claims.jti``; False if it was already used, or the cache is full."""
        current = int(time.time()) if now is None else now
        while self._seen and next(iter(self._seen.values())) <= current:
            self._seen.popitem(last=False)
        if claims.jti in self._seen or len(self._seen) >= self._capacity:
            return False
        self._seen[claims.jti] = claims.exp + self._leeway
        return True

    def __len__(self) -> int:
        return len(self._seen)
