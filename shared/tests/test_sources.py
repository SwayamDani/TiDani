"""display_source and result_match, as data/vectors/sources.json says; the TypeScript twin is
cloud/packages/contracts/test/sources.test.ts."""

from __future__ import annotations

from typing import Any

import pytest

from swarm_contracts.data import vectors
from swarm_contracts.retrieve import display_source, result_match

_CASES: list[dict[str, Any]] = vectors("sources")["cases"]


@pytest.mark.parametrize("case", _CASES, ids=[c["name"] for c in _CASES])
def test_display_source(case: dict[str, Any]) -> None:
    assert display_source(case["source"], case["rel_path"]) == case["expected"]


@pytest.mark.parametrize(
    ("metadata", "expected"),
    [
        ({"match": "match"}, "match"),
        ({"match": "weak"}, "weak"),
        ({"match": "no_match"}, None),
        ({}, None),
        ({"match": 1}, None),
    ],
)
def test_result_match(metadata: dict[str, Any], expected: str | None) -> None:
    assert result_match(metadata) == expected
