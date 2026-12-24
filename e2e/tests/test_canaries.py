"""E7 — nothing a person asked or read leaves through telemetry (REMEDIATION_PLAN.md P6.6).

Canary prompts run through a normal, a deep, a tabular and a failing session.
The failing one makes the stub LLM answer 500 with an error that quotes the
request, the way real servers do. Then no canary, corpus marker or account
email may appear in:

- anything sent to Sentry (the aligners and the Workers; PostHog went with the server);
- the Workers' (QueryDO's among them) output;
- anything the Workers stored, in plaintext (D1, every Durable Object, R2:
  accounts, history, query events, everything).

QueryDO reports to neither Sentry nor Langfuse (RFC 0001 plan P6): its generations are
log lines, which name each purpose and carry none of the content.
"""

from __future__ import annotations

import time

import pytest

from tests.conftest import QUESTION, USERS, Stack

# Asserts on what the echoing stub LLM saw or said.
pytestmark = [pytest.mark.e2e, pytest.mark.stub_llm]

CANARIES = {
    "normal": "E2E-CANARY-NORMAL-7c1d",
    "deep": "E2E-CANARY-DEEP-0b9e",
    "tabular": "E2E-CANARY-TABLE-55aa",
    "failing": "E2E-CANARY-FAIL-3f60",
}
CORPUS = ("E2E-MARKER-A-PUBLIC", "E2E-MARKER-A-INTERNAL", "E2E-MARKER-A-SECRET", "E2E-MARKER-A-TABLE")
EMAIL = "@e2e.example"
SENTRY_FLUSH_S = 10


@pytest.fixture(scope="module")
def sessions(stack: Stack) -> dict[str, object]:
    answers = {
        "normal": stack.ask("owner-a", f"{QUESTION} {CANARIES['normal']}"),
        "deep": stack.ask("owner-a", f"{QUESTION} {CANARIES['deep']}", deep=True, timeout=240),
        "tabular": stack.ask("owner-a", f"What was the Q1 revenue per region in sales.csv? {CANARIES['tabular']}"),
        # The whole question, so the node finds something: with no hit (the Rust node's relevance
        # floor) the answer needs no model, and the stub's 500 would never come.
        "failing": stack.ask("owner-a", f"E2E-FAIL {CANARIES['failing']} {QUESTION}"),
    }
    # The content did reach the person: the stack really ran on it.
    assert "E2E-MARKER-A-SECRET" in answers["normal"].text
    assert any(f.get("type") == "error" for f in answers["failing"].frames)

    # The aligners' Sentry sends from a background thread, flushed within a few seconds.
    time.sleep(SENTRY_FLUSH_S)
    return {"captured": stack.telemetry()}


def _leaks(text: str) -> list[str]:
    found = [c for c in (*CANARIES.values(), *CORPUS) if c in text]
    return found + ([EMAIL] if EMAIL in text else [])


def test_e7_telemetry_payloads_carry_no_content(sessions: dict) -> None:
    for item in sessions["captured"]:
        assert not _leaks(item["body"]), f"{item['method']} {item['path']} carried {_leaks(item['body'])}"


def test_e7_generations_are_logged_by_purpose(stack: Stack, sessions: dict) -> None:
    logs = stack.logs("workers")
    for purpose in ("rewrite", "synthesis", "sql", "deep"):
        assert f'"event":"llm_generation","purpose":"{purpose}"' in logs, purpose


def test_e7_logs_carry_no_content(stack: Stack, sessions: dict) -> None:
    leaks = _leaks(stack.logs("workers"))
    assert not leaks, f"workers logged {leaks}"




def test_e7_the_workers_store_no_content_in_plaintext(stack: Stack, sessions: dict) -> None:
    # History is sealed under each person's keys in UserDO (P5.1); query events are metadata.
    found = stack.state_files_containing((*CANARIES.values(), *CORPUS))
    assert not found, found


def test_e7_no_email_is_stored_in_plaintext(stack: Stack, sessions: dict) -> None:
    # Sealed in AccountDO and in OrgDO's people; D1 holds only their blind index, and the audit
    # trail and rule history hold account ids.
    found = stack.state_files_containing(tuple(email for email, _ in USERS.values()))
    assert not found, found
