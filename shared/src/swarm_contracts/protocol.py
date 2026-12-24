"""Relay protocol v2: every message between the server and the orchestrator.

Both ends validate every frame with these models and drop anything that does
not fit. Every message that touches tenant data carries ``org_id``, and the
server checks it against the session it belongs to. See REMEDIATION_PLAN.md §3.2.

Use :data:`ServerToOrchestrator` / :data:`OrchestratorToServer` (discriminated
on ``type``) to parse a frame, e.g. ``parse_server_message(raw_json)``.
"""

from __future__ import annotations

from enum import StrEnum
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, TypeAdapter

from swarm_contracts.clearance import MIN_CLEARANCE, Clearance
from swarm_contracts.ids import NodeIdField, OrgIdField, RequestIdField, SessionIdField, UserIdField
from swarm_contracts.limits import (
    MAX_ANSWER_CHARS,
    MAX_AUDIO_BYTES,
    MAX_EVENT_CHARS,
    MAX_NODES_PER_SESSION,
    MAX_PROMPT_CHARS,
    MAX_RESULTS_PER_NODE,
    MAX_SOURCES_PER_ANSWER,
    MAX_SOURCES_PER_NODE,
    MAX_TURN_CHARS,
    MAX_TURNS,
)
from swarm_contracts.retrieve import RetrievedChunk, RetrieveRequest, SourceName, SourceRef, Vertical

Version = Literal[2]
PROTOCOL_VERSION: Version = 2
Grant = Annotated[str, Field(min_length=1, max_length=4_096)]
ShortText = Annotated[str, Field(max_length=200)]


class Message(BaseModel):
    """Base of every relay frame: frozen, no unknown fields, versioned."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    v: Version = PROTOCOL_VERSION


# ---------------------------------------------------------------------------
# Shared parts
# ---------------------------------------------------------------------------


class Principal(BaseModel):
    """Who a session or call is on behalf of. Identified by account id only — never by email."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    user_id: UserIdField
    role: Literal["admin", "member"]


class Query(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    prompt: Annotated[str, Field(min_length=1, max_length=MAX_PROMPT_CHARS)]
    mode: Literal["normal", "deep"] = "normal"


class Turn(BaseModel):
    """One earlier turn. ``level`` is the highest level of what it drew on.

    An assistant turn's level is the highest level among its sources (the server
    records them with the answer); a person's own words are the lowest level.
    The orchestrator uses it to keep a turn away from an LLM endpoint that may
    not see that level (REMEDIATION_PLAN.md P6.5).
    """

    model_config = ConfigDict(frozen=True, extra="forbid")

    role: Literal["user", "assistant"]
    content: Annotated[str, Field(max_length=MAX_TURN_CHARS)]
    level: Clearance = MIN_CLEARANCE


class Context(BaseModel):
    """Earlier turns of the conversation, already filtered by the server to what the user may still see."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    turns: Annotated[list[Turn], Field(max_length=MAX_TURNS)] = []


class SessionNode(BaseModel):
    """A node the user may query in this session, with the grant that proves it.

    ``grant`` is an Ed25519 JWT the server signed for this person, this node and
    this session (REMEDIATION_PLAN.md §3.3). The orchestrator cannot read, widen
    or forge it: it passes the grant through untouched and never decides access.
    """

    model_config = ConfigDict(frozen=True, extra="forbid")

    node_id: NodeIdField
    name: Annotated[str, Field(min_length=1, max_length=200)]
    scope: Literal["company", "team"]
    grant: Grant


class Outcome(StrEnum):
    OK = "ok"
    NO_RESULTS = "no_results"


class Telemetry(BaseModel):
    """What the server records about a finished query. Deliberately has no content fields."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    outcome: Outcome
    intent: ShortText | None = None
    verticals: list[Vertical] = []
    node_ids: Annotated[list[NodeIdField], Field(max_length=MAX_NODES_PER_SESSION)] = []
    chunks_returned: Annotated[int, Field(ge=0)] = 0
    stage_ms: dict[ShortText, Annotated[int, Field(ge=0)]] = {}
    prompt_version: ShortText | None = None


class ErrorCode(StrEnum):
    """Why a session or call failed. Clients see the code, never exception text."""

    BACKPRESSURE = "backpressure"
    CANCELLED = "cancelled"
    DEADLINE_EXCEEDED = "deadline_exceeded"
    INTERNAL = "internal"
    INVALID_REQUEST = "invalid_request"
    LLM_UNAVAILABLE = "llm_unavailable"
    NO_NODES = "no_nodes"
    NODE_OFFLINE = "node_offline"
    NODE_ERROR = "node_error"
    GRANT_REJECTED = "grant_rejected"
    RELAY_DISCONNECTED = "relay_disconnected"
    TOO_LARGE = "too_large"


class TranscribeArgs(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    audio_b64: Annotated[str, Field(min_length=1, max_length=MAX_AUDIO_BYTES * 4 // 3 + 4)]
    filename: Annotated[str, Field(min_length=1, max_length=255)] = "audio.webm"
    content_type: Annotated[str, Field(min_length=1, max_length=100)] = "audio/webm"


class TranscribeResult(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    text: Annotated[str, Field(max_length=MAX_PROMPT_CHARS * 4)]


# ---------------------------------------------------------------------------
# Server → orchestrator
# ---------------------------------------------------------------------------


class HelloAck(Message):
    type: Literal["hello_ack"] = "hello_ack"
    accepted: bool
    reason: ShortText | None = None


class SessionStart(Message):
    type: Literal["session.start"] = "session.start"
    session_id: SessionIdField
    org_id: OrgIdField
    principal: Principal
    query: Query
    context: Context = Context()
    nodes: Annotated[list[SessionNode], Field(max_length=MAX_NODES_PER_SESSION)]
    deadline_ms: Annotated[int, Field(gt=0, le=600_000)]


class SessionCancel(Message):
    type: Literal["session.cancel"] = "session.cancel"
    session_id: SessionIdField
    org_id: OrgIdField
    reason: ShortText


class RetrieveResult(Message):
    type: Literal["retrieve.result"] = "retrieve.result"
    session_id: SessionIdField
    org_id: OrgIdField
    request_id: RequestIdField
    node_id: NodeIdField  # stamped by the server from the channel the answer arrived on
    ok: bool
    results: Annotated[list[RetrievedChunk], Field(max_length=MAX_RESULTS_PER_NODE)] = []
    source_names: Annotated[list[SourceName], Field(max_length=MAX_SOURCES_PER_NODE)] = []  # ``sources`` mode
    error_code: ErrorCode | None = None


class RpcRequest(Message):
    type: Literal["rpc.request"] = "rpc.request"
    request_id: RequestIdField
    org_id: OrgIdField
    principal: Principal
    method: Literal["transcribe"]
    args: TranscribeArgs


class Ping(Message):
    type: Literal["ping"] = "ping"


# ---------------------------------------------------------------------------
# Orchestrator → server
# ---------------------------------------------------------------------------


class Hello(Message):
    type: Literal["hello"] = "hello"
    instance_id: Annotated[str, Field(min_length=1, max_length=100)]


class RetrieveRequestMessage(Message):
    type: Literal["retrieve.request"] = "retrieve.request"
    session_id: SessionIdField
    org_id: OrgIdField
    request_id: RequestIdField
    node_id: NodeIdField
    grant: Grant  # the node's grant from session.start, passed through as is
    payload: RetrieveRequest


class SessionEvent(Message):
    type: Literal["session.event"] = "session.event"
    session_id: SessionIdField
    org_id: OrgIdField
    kind: Literal["thinking", "token"]
    content: Annotated[str, Field(max_length=MAX_EVENT_CHARS)]


class SessionDone(Message):
    type: Literal["session.done"] = "session.done"
    session_id: SessionIdField
    org_id: OrgIdField
    answer: Annotated[str, Field(max_length=MAX_ANSWER_CHARS)]
    sources: Annotated[list[SourceRef], Field(max_length=MAX_SOURCES_PER_ANSWER)] = []
    source_levels: dict[NodeIdField, Clearance] = {}
    # What later turns of the conversation should see besides the answer
    # (deep mode's sub-questions and findings). Stored with the answer, never shown.
    context_note: Annotated[str, Field(max_length=MAX_TURN_CHARS)] | None = None
    telemetry: Telemetry


class SessionError(Message):
    type: Literal["session.error"] = "session.error"
    session_id: SessionIdField
    org_id: OrgIdField
    code: ErrorCode
    retryable: bool = False


class RpcResponse(Message):
    type: Literal["rpc.response"] = "rpc.response"
    request_id: RequestIdField
    org_id: OrgIdField
    ok: bool
    result: TranscribeResult | None = None
    error_code: ErrorCode | None = None


class Pong(Message):
    type: Literal["pong"] = "pong"


ServerToOrchestrator = Annotated[
    HelloAck | SessionStart | SessionCancel | RetrieveResult | RpcRequest | Ping,
    Field(discriminator="type"),
]
OrchestratorToServer = Annotated[
    Hello | RetrieveRequestMessage | SessionEvent | SessionDone | SessionError | RpcResponse | Pong,
    Field(discriminator="type"),
]

_SERVER_TO_ORCHESTRATOR: TypeAdapter[ServerToOrchestrator] = TypeAdapter(ServerToOrchestrator)
_ORCHESTRATOR_TO_SERVER: TypeAdapter[OrchestratorToServer] = TypeAdapter(OrchestratorToServer)


def parse_server_message(raw: str | bytes) -> ServerToOrchestrator:
    """Validate a frame the orchestrator received. Raises ``pydantic.ValidationError``."""
    return _SERVER_TO_ORCHESTRATOR.validate_json(raw)


def parse_orchestrator_message(raw: str | bytes) -> OrchestratorToServer:
    """Validate a frame the server received. Raises ``pydantic.ValidationError``."""
    return _ORCHESTRATOR_TO_SERVER.validate_json(raw)


def encode(message: Message) -> str:
    """Serialise a message for the wire."""
    return message.model_dump_json()
