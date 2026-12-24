"""E9 — one prompt limit end to end, and a bounded search however long the prompt (P7.11)."""

from __future__ import annotations

import pytest

from tests.conftest import Stack

# Asserts on what the echoing stub LLM saw or said.
pytestmark = [pytest.mark.e2e, pytest.mark.stub_llm]


def test_e9_a_long_prompt_is_answered_through_condensed_searches(stack: Stack) -> None:
    pasted = "The customer wrote again about the invoice and the delivery. " * 100  # ~6,000 characters
    answer = stack.ask("owner-a", f"{pasted}What does the company handbook say about the office hours?")
    assert answer.done is not None, answer.frames[-1]
    # The search that found it was condensed: the prompt itself is far longer than any node accepts.
    assert "E2E-MARKER-A-PUBLIC" in answer.text


def test_e9_a_prompt_over_the_limit_is_refused_with_a_reason(stack: Stack) -> None:
    answer = stack.ask("owner-a", "x" * 16_001)
    [error] = [f for f in answer.frames if f.get("type") == "error"]
    assert error["code"] == "too_large" and "too long" in error["message"]
