"""End-to-end guarantees, asserted through the real stack.

A test that fails because of an open audit finding is a strict xfail naming
that finding; the remediation step that fixes it removes the marker
(REMEDIATION_PLAN.md P0.5). E1, E2 and E4 lost theirs with the relay v2
cutover (P3): the server now chooses the nodes, enforces each node's floor and
signs every retrieval, and retrieval requests are typed. Since P6 the choosing
and signing are OrgDO's, and the questions run on UserDO and QueryDO.

E5 and E6 (the orchestrator keeps no state, serves no API) went with the
orchestrator (RFC 0001 plan P6.4): QueryDO keeps a question's frames in memory
only and deletes its storage at the end, which its own tests check.
"""

from __future__ import annotations

import pytest

from tests.conftest import Stack

pytestmark = pytest.mark.e2e

A_MARKERS = ("E2E-MARKER-A-PUBLIC", "E2E-MARKER-A-INTERNAL", "E2E-MARKER-A-SECRET", "E2E-MARKER-A-TABLE")
B_MARKERS = ("E2E-MARKER-B-PUBLIC", "E2E-MARKER-B-SECRET")


# ---------------------------------------------------------------------------
# E1 — clearance decides what a user can read
# ---------------------------------------------------------------------------


@pytest.mark.stub_llm  # the stub echoes its context, so markers show what reached the model
def test_e1_a_low_clearance_user_never_sees_classified_text(stack: Stack) -> None:
    answer = stack.ask("low-a")
    assert "E2E-MARKER-A-PUBLIC" in answer.text
    assert "E2E-MARKER-A-INTERNAL" not in answer.text
    assert "E2E-MARKER-A-SECRET" not in answer.text


@pytest.mark.stub_llm  # the stub echoes its context, so markers show what reached the model
def test_e1_a_low_clearance_user_never_sees_a_classified_table(stack: Stack) -> None:
    answer = stack.ask("low-a", "What was the Q1 revenue for each region in sales.csv?")
    # Any revenue question returns the revenue column, whichever SQL the node writes.
    leaked = [v for v in ("1200", "1430", "E2E-MARKER-A-TABLE") if v in answer.text]
    assert not leaked, f"rows of an M-classified table reached a level-A user: {leaked}"


@pytest.mark.stub_llm  # the stub echoes its context, so markers show what reached the model
def test_e1_a_high_clearance_user_sees_classified_text(stack: Stack) -> None:
    answer = stack.ask("high-a")
    assert "E2E-MARKER-A-SECRET" in answer.text
    assert "E2E-MARKER-A-INTERNAL" in answer.text


# ---------------------------------------------------------------------------
# E2 — tabular questions go through text-to-SQL
# ---------------------------------------------------------------------------


@pytest.mark.stub_llm  # the stub echoes its context, so markers show what reached the model
def test_e2_a_tabular_question_runs_sql(stack: Stack) -> None:
    stack.clear_llm_requests()
    stack.ask("owner-a", "What was the Q1 revenue for each region in sales.csv?")
    systems = [
        " ".join(m.get("content") or "" for m in r["body"].get("messages", []) if m.get("role") == "system")
        for r in stack.llm_requests()
        if r["path"] == "/v1/chat/completions"
    ]
    assert any("DuckDB SQL" in s for s in systems), "no SQL generation request reached the LLM"


# ---------------------------------------------------------------------------
# E3 — two workspaces never see each other's data
# ---------------------------------------------------------------------------


@pytest.mark.stub_llm  # the stub echoes its context, so markers show what reached the model
def test_e3_org_a_never_sees_org_b(stack: Stack) -> None:
    for user in ("owner-a", "high-a", "low-a"):
        answer = stack.ask(user)
        leaked = [m for m in B_MARKERS if m in answer.text]
        assert not leaked, f"{user} saw org B's data: {leaked}"


@pytest.mark.stub_llm  # the stub echoes its context, so markers show what reached the model
def test_e3_org_b_never_sees_org_a(stack: Stack) -> None:
    answer = stack.ask("owner-b")
    assert "E2E-MARKER-B-PUBLIC" in answer.text
    leaked = [m for m in A_MARKERS if m in answer.text]
    assert not leaked, f"org B saw org A's data: {leaked}"


# ---------------------------------------------------------------------------
# E4 — a user below a node's floor never has that node queried
# ---------------------------------------------------------------------------


@pytest.mark.stub_llm  # the stub echoes its context, so markers show what reached the model
def test_e4_a_user_below_the_node_floor_gets_nothing_from_it(stack: Stack) -> None:
    # The node's floor is OrgDO's to set (P4.8), through the admin API.
    assert stack.put("owner-a", "/relay/nodes/laptop/access", {"min_clearance": "M"}).status_code == 200
    try:
        answer = stack.ask("low-a")
    finally:
        assert stack.put("owner-a", "/relay/nodes/laptop/access", {"min_clearance": "A"}).status_code == 200
    touched = [m for m in A_MARKERS if m in answer.text]
    assert not touched, f"a node above the user's clearance was queried: {touched}"
