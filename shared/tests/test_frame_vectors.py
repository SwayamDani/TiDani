"""pydantic judges every shared frame vector as the file says; the TypeScript twin is frames.test.ts."""

from __future__ import annotations

import json
from typing import Any

import pytest
from pydantic import TypeAdapter, ValidationError

from swarm_contracts.aligner import AlignerRetrieveResponse, NodeProfile, NodeStats, ServerToAligner
from swarm_contracts.data import frame_vectors
from swarm_contracts.grants import GrantClaims
from swarm_contracts.protocol import OrchestratorToServer, ServerToOrchestrator

_ADAPTERS: dict[str, TypeAdapter[Any]] = {
    "relay-protocol-v2/server_to_orchestrator": TypeAdapter(ServerToOrchestrator),
    "relay-protocol-v2/orchestrator_to_server": TypeAdapter(OrchestratorToServer),
    "node-protocol-v2/server_to_node": TypeAdapter(ServerToAligner),
    "node-protocol-v2/node_to_server": TypeAdapter(AlignerRetrieveResponse),
    "node-protocol-v2/node_stats": TypeAdapter(NodeStats),
    "node-protocol-v2/node_profile": TypeAdapter(NodeProfile),
    "node-protocol-v2/grant_claims": TypeAdapter(GrantClaims),
}
_CASES: list[dict[str, Any]] = frame_vectors()["cases"]


@pytest.mark.parametrize("case", _CASES, ids=[c["name"] for c in _CASES])
def test_frame(case: dict[str, Any]) -> None:
    adapter = _ADAPTERS[case["schema"]]
    raw = json.dumps(case["frame"])
    if case["valid"]:
        assert adapter.dump_python(adapter.validate_json(raw), mode="json") == case["parsed"]
    else:
        with pytest.raises(ValidationError):
            adapter.validate_json(raw)
