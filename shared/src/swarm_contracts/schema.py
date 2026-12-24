"""JSON Schema snapshots of the wire protocols.

``python -m swarm_contracts.schema`` rewrites every file in :data:`SNAPSHOTS`:

* ``schema/relay-protocol-v2.json`` — server ↔ orchestrator;
* ``schema/node-protocol-v2.json`` — server ↔ aligner, and the claims inside a grant;

A test fails when the models change and a snapshot hasn't been regenerated,
so a wire-format change is always a visible diff in review. The TypeScript
types in ``cloud/packages/contracts`` are generated from these files, and
their own test fails when a snapshot changes and they haven't been.

What JSON Schema can't say is marked for the TypeScript generator: ``format``
on a string names a hand-written type (``uuid``, ``swarm-clearance``), and
``x-refine`` on a model names a hand-written check standing in for a
``model_validator``.
"""

from __future__ import annotations

import json
import sys
from collections.abc import Callable
from pathlib import Path
from typing import Any

from pydantic import TypeAdapter

from swarm_contracts.aligner import AlignerRetrieveResponse, NodeProfile, NodeStats, ServerToAligner
from swarm_contracts.grants import GrantClaims
from swarm_contracts.protocol import OrchestratorToServer, ServerToOrchestrator
from swarm_contracts.routing import NodeProfileV3, RoutingKey

_SCHEMA_DIR = Path(__file__).resolve().parents[2] / "schema"


def _relay() -> dict[str, Any]:
    return {
        "server_to_orchestrator": TypeAdapter(ServerToOrchestrator).json_schema(),
        "orchestrator_to_server": TypeAdapter(OrchestratorToServer).json_schema(),
    }


def _node() -> dict[str, Any]:
    return {
        "server_to_node": TypeAdapter(ServerToAligner).json_schema(),
        "node_to_server": AlignerRetrieveResponse.model_json_schema(),
        "node_stats": NodeStats.model_json_schema(),
        "node_profile": NodeProfile.model_json_schema(),
        "grant_claims": GrantClaims.model_json_schema(),
    }


SNAPSHOTS: dict[Path, Callable[[], dict[str, Any]]] = {
    _SCHEMA_DIR / "relay-protocol-v2.json": _relay,
    _SCHEMA_DIR / "node-protocol-v2.json": _node,
    _SCHEMA_DIR / "node-routing-v3.json": lambda: {
        "node_profile_v3": NodeProfileV3.model_json_schema(),
        "routing_key": RoutingKey.model_json_schema(),
    },
}


def render(path: Path) -> str:
    return json.dumps(SNAPSHOTS[path](), indent=2, sort_keys=True) + "\n"


def main() -> int:
    _SCHEMA_DIR.mkdir(parents=True, exist_ok=True)
    for path in SNAPSHOTS:
        path.write_text(render(path), encoding="utf-8", newline="\n")
        print(f"wrote {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
