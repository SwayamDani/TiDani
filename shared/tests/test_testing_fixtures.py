"""The two-org fixture really is the worst case: only the org id differs."""

from __future__ import annotations

from dataclasses import fields

from swarm_contracts.testing import ORG_A, ORG_B


def test_only_the_org_id_and_marker_differ() -> None:
    differing = {f.name for f in fields(ORG_A) if getattr(ORG_A, f.name) != getattr(ORG_B, f.name)}
    assert differing == {"org_id", "marker"}
