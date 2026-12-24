"""Fixture data for tenant-isolation tests (REMEDIATION_PLAN.md P0.6).

Two workspaces that differ in **nothing but their org id**: same node name,
same node id, same user id, same conversation id, same table name. That is the
worst case for isolation — any store, cache or routing table keyed by anything
less than the org id will mix them up, and the test that uses this data fails.

Every service's tests use these for each store, cache and routing table it
owns, so "two orgs never cross" is checked the same way everywhere.
"""

from __future__ import annotations

from dataclasses import dataclass

from swarm_contracts.ids import NodeId, OrgId, SessionId, UserId


@dataclass(frozen=True)
class Tenant:
    org_id: OrgId
    user_id: UserId
    node_id: NodeId
    session_id: SessionId
    conversation_id: str
    node_name: str
    table_name: str
    email: str
    marker: str  # a string only this tenant's data contains


_SHARED = {
    "user_id": UserId("7b0e3c1a-0000-4000-8000-00000000c0de"),
    "node_id": NodeId("5d1f9a2b-0000-4000-8000-00000000beef"),
    "session_id": SessionId("3c2b1a00-0000-4000-8000-00000000cafe"),
    "conversation_id": "9e8d7c6b-0000-4000-8000-00000000f00d",
    "node_name": "laptop",
    "table_name": "sales",
    "email": "same.person@example.com",
}

ORG_A = Tenant(org_id=OrgId("aaaaaaaa-0000-4000-8000-000000000001"), marker="TENANT-A-ONLY", **_SHARED)  # type: ignore[arg-type]
ORG_B = Tenant(org_id=OrgId("bbbbbbbb-0000-4000-8000-000000000002"), marker="TENANT-B-ONLY", **_SHARED)  # type: ignore[arg-type]
TWO_ORGS = (ORG_A, ORG_B)
