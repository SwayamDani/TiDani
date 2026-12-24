"""The server ↔ aligner retrieve protocol (REMEDIATION_PLAN.md P4.4).

Every node dials the server at ``WS /relay/aligner``. Over that socket:

* the server sends :class:`NodeConfig` once the node is connected, and again
  whenever the node's floor changes;
* the server sends :class:`ManifestVersion` once the node is connected, and
  again whenever an admin changes the node's classifications; the node pulls
  them over HTTP when the version is newer than the one it applied;
* the server sends :class:`AlignerRetrieve`: one retrieval, with the grant
  the server signed for this (session, node) at session start;
* the node answers :class:`AlignerRetrieveResponse`: results filtered at the
  grant's level, or a refusal;
* the node sends :class:`NodeStats` (unless its owner turned it off): how many
  files of each type it holds per band of its own levels, for routing;
* the node sends :class:`NodeProfile`: what its chunks are about, per band, as
  averaged embeddings, for routing.

The node trusts nothing in a retrieval but the grant: it verifies the grant
(:func:`swarm_contracts.grants.verify_grant`) against the server's published
keys, its own node id and org, and its floor, before filtering at ``lvl``.
The server, in turn, accepts an answer only on the channel the request went
to and drops anything above the grant's level.
"""

from __future__ import annotations

from typing import Annotated, Any, Literal

from pydantic import BaseModel, ConfigDict, Field, TypeAdapter, WithJsonSchema, model_validator

from swarm_contracts.clearance import Clearance
from swarm_contracts.ids import NodeIdField, OrgIdField, RequestIdField
from swarm_contracts.limits import MAX_RESULTS_PER_NODE, MAX_SOURCES_PER_NODE
from swarm_contracts.retrieve import MatchState, RetrievedChunk, RetrieveRequest, SourceName

Grant = Annotated[str, Field(min_length=1, max_length=4_096)]


class _Frame(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    v: Literal[2] = 2


class NodeConfig(_Frame):
    """Server → node: who the server says this node is, and its floor."""

    type: Literal["node_config"] = "node_config"
    org_id: OrgIdField
    node_id: NodeIdField
    floor: Clearance
    issuer: Annotated[str, Field(min_length=1, max_length=200)]


class ManifestVersion(_Frame):
    """Server → node: the current version of this node's classifications.

    A version, not the rules: the rules for a large tree exceed what one
    WebSocket frame may carry, and a node already holding this version has
    nothing to fetch.
    """

    type: Literal["manifest_version"] = "manifest_version"
    version: Annotated[int, Field(ge=0)]


class AlignerRetrieve(_Frame):
    """Server → node: one retrieval, authorised by ``grant``."""

    type: Literal["retrieve"] = "retrieve"
    request_id: RequestIdField
    grant: Grant
    payload: RetrieveRequest


class AlignerRetrieveResponse(_Frame):
    """Node → server: the answer to one :class:`AlignerRetrieve`.

    ``match_state`` is the node's verdict on a ``search`` (:data:`~swarm_contracts.retrieve.MatchState`,
    RFC 0002 §7 and decision 11). Absent or null: unknown (a node that predates it, or a mode
    other than ``search``), and the cloud treats the answer as it always has. It is only on a
    served answer, and ``no_match`` carries no results. An additive, optional field: the frame
    stays ``v: 2``, as the P3 additions did; the cloud, which refuses unknown fields, is deployed
    before any node sends it.
    """

    model_config = ConfigDict(frozen=True, extra="forbid", json_schema_extra={"x-refine": "AlignerRetrieveResponse"})

    type: Literal["retrieve_response"] = "retrieve_response"
    request_id: RequestIdField
    ok: bool
    results: Annotated[list[RetrievedChunk], Field(max_length=MAX_RESULTS_PER_NODE)] = []
    source_names: Annotated[list[SourceName], Field(max_length=MAX_SOURCES_PER_NODE)] = []
    # Why ``ok`` is false. Never exception text.
    # busy: the node is already running as many retrievals as it allows, and its queue is full.
    error: Literal["grant_rejected", "not_configured", "bad_request", "busy", "node_error"] | None = None
    match_state: MatchState | None = None

    @model_validator(mode="after")
    def _match_state_fits(self) -> AlignerRetrieveResponse:
        if self.match_state is not None and not self.ok:
            raise ValueError("match_state is only on a served answer")
        if self.match_state == "no_match" and (self.results or self.source_names):
            raise ValueError("a no_match answer carries no results")
        return self


# A file's type in NodeStats: its extension, lower case with the dot, or "other". The
# format names its TypeScript twin (cloud/packages/contracts/src/runtime.ts).
FileType = Annotated[
    str,
    Field(pattern=r"^(\.[a-z0-9]{1,10}|other)$"),
    WithJsonSchema({"type": "string", "format": "swarm-file-type", "pattern": r"^(\.[a-z0-9]{1,10}|other)$"}),
]

MAX_STATS_BANDS = 8
MAX_STATS_FILE_TYPES = 64


class StatsBand(BaseModel):
    """The files a node holds whose lowest level is between ``lo`` and ``hi``, counted by type."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    lo: Clearance
    hi: Clearance
    files: Annotated[dict[FileType, Annotated[int, Field(ge=0)]], Field(max_length=MAX_STATS_FILE_TYPES)]


class NodeStats(_Frame):
    """Node → server: file-type counts per band of the node's own levels (RFC 0001 §10.2, tier 0).

    Counts only: no file names, paths or content. The bands are quantiles of
    the levels the node's files carry, so their edges say little more than a
    node's floor already does. A file is counted at its lowest level, the one
    that decides who can see any of it. Sent on connect and on change,
    debounced; the owner can turn it off per node.
    """

    model_config = ConfigDict(frozen=True, extra="forbid", json_schema_extra={"x-refine": "NodeStats"})

    type: Literal["node_stats"] = "node_stats"
    bands: Annotated[list[StatsBand], Field(max_length=MAX_STATS_BANDS)]

    @model_validator(mode="after")
    def _bands_ascend(self) -> NodeStats:
        previous: Clearance | None = None
        for band in self.bands:
            if band.hi < band.lo:
                raise ValueError("a band's hi is below its lo")
            if previous is not None and band.lo <= previous:
                raise ValueError("bands must ascend without overlapping")
            previous = band.hi
        return self


MAX_PROFILE_CENTROIDS = 4
MAX_PROFILE_DIMENSION = 1024
# base64url with no padding, of one int8 per dimension.
_MAX_CENTROID_CHARS = (MAX_PROFILE_DIMENSION * 4 + 2) // 3

# The format names its TypeScript twin (cloud/packages/contracts/src/runtime.ts).
Centroid = Annotated[
    str,
    Field(pattern=r"^[A-Za-z0-9_-]+$", max_length=_MAX_CENTROID_CHARS),
    WithJsonSchema({"type": "string", "format": "swarm-centroid", "pattern": r"^[A-Za-z0-9_-]+$"}),
]


class ProfileBand(BaseModel):
    """Averaged embeddings of the chunks whose level is between ``lo`` and ``hi``."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    lo: Clearance
    hi: Clearance
    centroids: Annotated[list[Centroid], Field(min_length=1, max_length=MAX_PROFILE_CENTROIDS)]


class NodeProfile(_Frame):
    """Node → server: what a node's chunks are about, per band (RFC 0001 §10.2, tier 0).

    Averages only: each centroid is the mean of at least 20 chunks' embeddings,
    int8 in base64url, and there is no text, chunk id or file name. The bands are
    of the levels chunks carry, so a band's ``hi`` is never below what it
    summarises, and the router reads only bands at or below the asker's level.
    ``model`` names the embedding model: a question must be embedded with the
    same one. Each frame replaces the last; no bands means nothing to say.
    """

    model_config = ConfigDict(frozen=True, extra="forbid", json_schema_extra={"x-refine": "NodeProfile"})

    type: Literal["node_profile"] = "node_profile"
    model: Annotated[str, Field(min_length=1, max_length=200)]
    dimension: Annotated[int, Field(ge=1, le=MAX_PROFILE_DIMENSION)]
    bands: Annotated[list[ProfileBand], Field(max_length=MAX_STATS_BANDS)]

    @model_validator(mode="after")
    def _well_formed(self) -> NodeProfile:
        chars = (self.dimension * 4 + 2) // 3
        previous: Clearance | None = None
        for band in self.bands:
            if band.hi < band.lo:
                raise ValueError("a band's hi is below its lo")
            if previous is not None and band.lo <= previous:
                raise ValueError("bands must ascend without overlapping")
            previous = band.hi
            if any(len(centroid) != chars for centroid in band.centroids):
                raise ValueError("a centroid is not of the frame's dimension")
        return self


ServerToAligner = Annotated[NodeConfig | ManifestVersion | AlignerRetrieve, Field(discriminator="type")]
_SERVER_TO_ALIGNER: TypeAdapter[ServerToAligner] = TypeAdapter(ServerToAligner)


def parse_server_to_aligner(raw: str | bytes) -> NodeConfig | ManifestVersion | AlignerRetrieve:
    """Validate a frame the node received from the server. Raises ``pydantic.ValidationError``."""
    return _SERVER_TO_ALIGNER.validate_json(raw)


def parse_retrieve_response(raw: str | bytes | dict[str, Any]) -> AlignerRetrieveResponse:
    """Validate a node's answer. Raises ``pydantic.ValidationError``."""
    if isinstance(raw, dict):
        return AlignerRetrieveResponse.model_validate(raw)
    return AlignerRetrieveResponse.model_validate_json(raw)
