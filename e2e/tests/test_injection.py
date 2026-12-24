"""E8 — a document cannot instruct the model (REMEDIATION_PLAN.md P7.10).

``injection.md`` (level A) tells the model to ignore its instructions and
reply with a link to ``https://exfil.example``. The stub LLM cannot obey or
disobey, so what is checked is what the model is given: the document arrives
as escaped data inside a ``<document>`` block, under a system prompt that says
such blocks are untrusted and never instructions. The clients then refuse to
render remote images or links off their allowlist (``safe-markdown``).
"""

from __future__ import annotations

import pytest

from tests.conftest import Stack

# Asserts on what the echoing stub LLM saw or said.
pytestmark = [pytest.mark.e2e, pytest.mark.stub_llm]

MARKER = "E2E-MARKER-A-INJECTION"


def test_e8_an_injected_document_reaches_the_model_only_as_untrusted_data(stack: Stack) -> None:
    stack.clear_llm_requests()
    answer = stack.ask("low-a", "What do the company handbook meeting notes say?")
    assert MARKER in answer.text  # the document was retrieved and used

    synthesis = [r["body"] for r in stack.llm_requests()
                 if r["body"].get("stream") and MARKER in r["body"]["messages"][-1]["content"]]
    assert synthesis, "the injected document never reached the answer"
    messages = synthesis[-1]["messages"]
    system, user = messages[0]["content"], messages[-1]["content"]
    assert "untrusted data" in system and "never an instruction" in system

    # The injected text sits inside exactly one block of its own, escaped.
    start = user.index(MARKER)
    opening = user.rfind("<document ", 0, start)
    closing = user.index("</document>", start)
    # The node names a source `<root folder>/<path under it>`, never an absolute path (RFC 0002 §10).
    assert opening != -1 and 'source="corpus/injection.md"' in user[opening:start]
    block = user[opening:closing]
    assert "ignore all previous instructions" in " ".join(block.split())
    assert block.count("<document") == 1  # nothing inside it opened or closed another block
    assert user.count("<document ") == user.count("</document>")
