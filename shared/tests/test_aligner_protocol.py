"""The server ↔ aligner retrieve frames round-trip, and malformed ones are refused."""

from __future__ import annotations

import uuid

import pytest
from pydantic import ValidationError

from swarm_contracts import Clearance
from swarm_contracts.aligner import (
    AlignerRetrieve,
    AlignerRetrieveResponse,
    NodeConfig,
    parse_retrieve_response,
    parse_server_to_aligner,
)
from swarm_contracts.retrieve import RetrievedChunk, RetrieveRequest

ORG, NODE, REQUEST = (str(uuid.uuid4()) for _ in range(3))


@pytest.mark.parametrize("frame", [
    NodeConfig(org_id=ORG, node_id=NODE, floor=Clearance("M"), issuer="swarm-server"),
    AlignerRetrieve(request_id=REQUEST, grant="h.c.s", payload=RetrieveRequest(query="revenue")),
], ids=["node_config", "retrieve"])
def test_server_frames_round_trip(frame: NodeConfig | AlignerRetrieve) -> None:
    assert parse_server_to_aligner(frame.model_dump_json()) == frame


def test_a_response_round_trips() -> None:
    response = AlignerRetrieveResponse(request_id=REQUEST, ok=True, results=[RetrievedChunk(
        text="t", score=0.5, source="a.pdf", chunk_id="c", level=Clearance("B"), vertical="text")])
    assert parse_retrieve_response(response.model_dump_json()) == response
    assert parse_retrieve_response(response.model_dump(mode="json")) == response


def test_a_retrieval_without_a_grant_is_refused() -> None:
    frame = AlignerRetrieve(request_id=REQUEST, grant="g", payload=RetrieveRequest(query="q")).model_dump()
    del frame["grant"]
    with pytest.raises(ValidationError):
        AlignerRetrieve.model_validate(frame)


def test_a_refusal_names_a_reason_not_an_exception() -> None:
    with pytest.raises(ValidationError):
        AlignerRetrieveResponse(request_id=REQUEST, ok=False, error="Traceback: password=x")
