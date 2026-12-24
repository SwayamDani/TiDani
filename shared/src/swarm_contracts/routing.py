"""Frames a node and the cloud use to route questions without the node sending its content.

Two frames, both of node-protocol-v2 (the ``v: 2`` envelope) except the profile's own version:

* ``routing_key`` (server -> node, ``v: 2``): a per-workspace secret, 32 random bytes in
  base64url, with its ``key_id`` and ``profile_version``, the newest ``node_profile`` version
  the cloud reads. The cloud sends it after ``node_config`` on every connect and on rotation.
* ``node_profile`` v3 (node -> server): per clearance band, up to 16 centroids (each the mean
  of at least 20 chunks) and two Bloom filters, ``terms`` (identifier-like terms of the band's
  chunks) and ``names`` (names of files whose lowest chunk is in the band). A filter holds only
  keyed hashes of terms, never the terms.

Versioning and negotiation. Every node-protocol-v2 frame has ``v: 2`` and refuses unknown
fields, and ``node_config`` must not gain fields (an old node would refuse the whole frame, never
get its floor and refuse every grant). So the capability is a new frame type: an old node
ignores an unknown type. A node sends ``node_profile`` v3 only on a connection on which it
received a valid ``routing_key`` with ``profile_version >= 3``; otherwise it sends the v2 frame
exactly as before. A new cloud accepts v2 (old nodes) and v3; an old cloud never sends
``routing_key``, so it never receives v3.

Who can test membership. Each filter is keyed by ``filter_key`` (HMAC-SHA-256 of the workspace
routing key over the filter's kind and band), so only a holder of the workspace routing key can
test a term against it: the cloud's router and, since the key is sent to every node of the
workspace, any node of the workspace, if it ever obtained another node's filters, which the
cloud never sends to nodes. Filters leak neither terms nor the key.

Size. At most 8 bands x (16 centroids of about 1.4 KB, one 32 KiB terms filter and one 8 KiB
names filter, each base64url): about 620 KB of JSON, below the 1 MiB message limit.

``tests/test_routing_vectors.py`` pins the models, :func:`filter_key` and :func:`bloom_contains`
to ``data/vectors/routing.json``, which the TypeScript and Rust twins read too.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import re
from typing import Annotated, Literal

from pydantic import AfterValidator, BaseModel, ConfigDict, Field, WithJsonSchema, model_validator

from swarm_contracts.aligner import Centroid
from swarm_contracts.clearance import Clearance

MAX_PROFILE_V3_CENTROIDS = 16
MIN_CLUSTER_CHUNKS = 20
MAX_TERM_FILTER_BITS = 262_144
MAX_NAME_FILTER_BITS = 65_536
MIN_FILTER_BITS = 64
MAX_FILTER_HASHES = 32
BLOOM_FORMAT_VERSION = 1
BLOOM_HEADER_LEN = 6
ROUTING_KEY_LEN = 32
FILTER_KEY_LABEL = "swarm-routing-filter/v1"

_MAX_BANDS = 8
_MAX_DIMENSION = 1024
_B64URL = re.compile(r"[A-Za-z0-9_-]*")
_KEY_ID_PATTERN = r"^[A-Za-z0-9_-]{1,64}$"
_MAX_BITS_CHARS = ((BLOOM_HEADER_LEN + MAX_TERM_FILTER_BITS // 8) * 4 + 2) // 3


def _b64url_decode(text: str) -> bytes:
    """Strict base64url without padding: no ``=``, no other character, canonical trailing bits."""
    if _B64URL.fullmatch(text) is None or len(text) % 4 == 1:
        raise ValueError("not base64url without padding")
    raw = base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))
    if base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii") != text:
        raise ValueError("not canonical base64url")
    return raw


def _check_key(value: str) -> str:
    if len(_b64url_decode(value)) != ROUTING_KEY_LEN:
        raise ValueError(f"a routing key is {ROUTING_KEY_LEN} bytes")
    return value


# The formats name hand-written TypeScript twins (cloud/packages/contracts/src/routing-runtime.ts).
KeyId = Annotated[
    str,
    Field(pattern=_KEY_ID_PATTERN),
    WithJsonSchema({"type": "string", "format": "swarm-key-id", "pattern": _KEY_ID_PATTERN}),
]
RoutingKeyText = Annotated[
    str,
    Field(pattern=r"^[A-Za-z0-9_-]{43}$"),
    AfterValidator(_check_key),
    WithJsonSchema({"type": "string", "format": "swarm-routing-key", "pattern": r"^[A-Za-z0-9_-]{43}$"}),
]
BloomBits = Annotated[
    str,
    Field(pattern=r"^[A-Za-z0-9_-]+$", max_length=_MAX_BITS_CHARS),
    WithJsonSchema({"type": "string", "format": "swarm-bloom-bits", "pattern": r"^[A-Za-z0-9_-]+$"}),
]


class RoutingKey(BaseModel):
    """Server -> node: the workspace's routing key, and the newest node_profile version the cloud reads."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    v: Literal[2] = 2
    type: Literal["routing_key"] = "routing_key"
    key_id: KeyId
    key: RoutingKeyText
    profile_version: Annotated[int, Field(ge=3)]


class BloomFilter(BaseModel):
    """A Bloom filter of keyed term hashes (swarm_tokenizer's wire format, base64url)."""

    model_config = ConfigDict(frozen=True, extra="forbid", json_schema_extra={"x-refine": "BloomFilter"})

    key_id: KeyId
    tokenizer_version: Annotated[int, Field(ge=1)]
    m: Annotated[int, Field(ge=MIN_FILTER_BITS, le=MAX_TERM_FILTER_BITS)]
    k: Annotated[int, Field(ge=1, le=MAX_FILTER_HASHES)]
    bits: BloomBits

    @model_validator(mode="after")
    def _bits_match(self) -> BloomFilter:
        raw = _b64url_decode(self.bits)
        if len(raw) != BLOOM_HEADER_LEN + (self.m + 7) // 8:
            raise ValueError("bits is not the length m says")
        if raw[0] != BLOOM_FORMAT_VERSION:
            raise ValueError("unknown bloom format version")
        if raw[1] != self.k:
            raise ValueError("bits header disagrees with k")
        if int.from_bytes(raw[2:6], "little") != self.m:
            raise ValueError("bits header disagrees with m")
        return self


class CentroidV3(BaseModel):
    """An averaged embedding (int8, base64url) and how many chunks it averages."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    c: Centroid
    n: Annotated[int, Field(ge=MIN_CLUSTER_CHUNKS)]


class ProfileBandV3(BaseModel):
    """What the chunks whose level is between ``lo`` and ``hi`` are about."""

    model_config = ConfigDict(frozen=True, extra="forbid", json_schema_extra={"x-refine": "ProfileBandV3"})

    lo: Clearance
    hi: Clearance
    centroids: Annotated[list[CentroidV3], Field(max_length=MAX_PROFILE_V3_CENTROIDS)]
    terms: BloomFilter | None = None
    names: BloomFilter | None = None

    @model_validator(mode="after")
    def _well_formed(self) -> ProfileBandV3:
        if self.hi < self.lo:
            raise ValueError("a band's hi is below its lo")
        if not self.centroids and self.terms is None and self.names is None:
            raise ValueError("a band says nothing: no centroids, terms or names")
        if self.names is not None and self.names.m > MAX_NAME_FILTER_BITS:
            raise ValueError("the names filter is above its size cap")
        return self


class NodeProfileV3(BaseModel):
    """Node -> server: what a node's chunks are about, per band, with keyed term and name filters.

    Each frame replaces the last; no bands means nothing to say. ``model`` names the embedding
    model: a question must be embedded with the same one.
    """

    model_config = ConfigDict(frozen=True, extra="forbid", json_schema_extra={"x-refine": "NodeProfileV3"})

    v: Literal[3] = 3
    type: Literal["node_profile"] = "node_profile"
    model: Annotated[str, Field(min_length=1, max_length=200)]
    dimension: Annotated[int, Field(ge=1, le=_MAX_DIMENSION)]
    bands: Annotated[list[ProfileBandV3], Field(max_length=_MAX_BANDS)]

    @model_validator(mode="after")
    def _well_formed(self) -> NodeProfileV3:
        chars = (self.dimension * 4 + 2) // 3
        previous: Clearance | None = None
        for band in self.bands:
            if previous is not None and band.lo <= previous:
                raise ValueError("bands must ascend without overlapping")
            previous = band.hi
            if any(len(centroid.c) != chars for centroid in band.centroids):
                raise ValueError("a centroid is not of the frame's dimension")
        return self


def filter_key(routing_key: bytes, kind: str, lo: str, hi: str) -> bytes:
    """The key of one band's filter: HMAC-SHA-256 of the label, kind and band under the routing key."""
    if kind not in ("terms", "names"):
        raise ValueError("kind is 'terms' or 'names'")
    message = b"\0".join([FILTER_KEY_LABEL.encode(), kind.encode(), lo.encode(), hi.encode()])
    return hmac.new(routing_key, message, hashlib.sha256).digest()


def bloom_contains(bits: bytes, key: bytes, term: str) -> bool:
    """Whether a serialised filter (its wire bytes, header included) may hold ``term`` under ``key``."""
    if len(bits) < BLOOM_HEADER_LEN or bits[0] != BLOOM_FORMAT_VERSION:
        raise ValueError("not a bloom filter")
    k = bits[1]
    m = int.from_bytes(bits[2:6], "little")
    body = bits[BLOOM_HEADER_LEN:]
    if not 1 <= k <= MAX_FILTER_HASHES or m < 1 or len(body) != (m + 7) // 8:
        raise ValueError("not a bloom filter")
    digest = hmac.new(key, term.encode("utf-8"), hashlib.sha256).digest()[:16]
    h1 = int.from_bytes(digest[:8], "big")
    h2 = int.from_bytes(digest[8:], "big") | 1
    mask = (1 << 64) - 1
    for i in range(k):
        bit = ((h1 + i * h2) & mask) % m
        if not body[bit // 8] & (1 << (bit % 8)):
            return False
    return True
