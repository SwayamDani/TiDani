"""pydantic judges every tabular metadata vector as the file says; the TypeScript twin is
cloud/packages/context/test/tabular.test.ts."""

from __future__ import annotations

from typing import Any

import pytest
from pydantic import ValidationError

from swarm_contracts.data import vectors
from swarm_contracts.tabular import parse_tabular_metadata

_CASES: list[dict[str, Any]] = vectors("tabular_metadata")["cases"]


@pytest.mark.parametrize("case", _CASES, ids=[c["name"] for c in _CASES])
def test_tabular_metadata(case: dict[str, Any]) -> None:
    if case["valid"]:
        parsed = parse_tabular_metadata(case["metadata"])
        assert parsed.kind == case["metadata"]["kind"]
    else:
        with pytest.raises(ValidationError):
            parse_tabular_metadata(case["metadata"])
