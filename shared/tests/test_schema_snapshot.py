"""A wire-format change must come with regenerated snapshots."""

from __future__ import annotations

import importlib
import pkgutil
from pathlib import Path

import pytest
from pydantic import BaseModel

import swarm_contracts
from swarm_contracts.schema import SNAPSHOTS, render


@pytest.mark.parametrize("path", sorted(SNAPSHOTS), ids=lambda p: p.name)
def test_snapshot_is_current(path: Path) -> None:
    assert path.read_text(encoding="utf-8") == render(path), (
        "wire protocol models changed: run `uv run python -m swarm_contracts.schema` in shared/ "
        f"and commit the updated schema/{path.name}"
    )


def _models() -> list[type[BaseModel]]:
    for info in pkgutil.iter_modules(swarm_contracts.__path__):
        importlib.import_module(f"swarm_contracts.{info.name}")
    seen: list[type[BaseModel]] = []
    stack: list[type[BaseModel]] = [BaseModel]
    while stack:
        for sub in stack.pop().__subclasses__():
            if sub.__module__.startswith("swarm_contracts.") and sub not in seen:
                seen.append(sub)
            stack.append(sub)
    return seen


@pytest.mark.parametrize("model", _models(), ids=lambda m: m.__name__)
def test_validators_are_marked_for_typescript(model: type[BaseModel]) -> None:
    """JSON Schema can't carry a validator, so the generated TypeScript would silently skip it.

    A model with one says so with ``x-refine``, and the TypeScript generator
    refuses to build until the named check exists.
    """
    decorators = model.__pydantic_decorators__
    if decorators.model_validators or decorators.field_validators:
        assert "x-refine" in model.model_json_schema(), (
            f"{model.__name__} has a validator: add json_schema_extra={{'x-refine': '{model.__name__}'}} "
            "and its twin in cloud/packages/contracts/src/refinements.ts"
        )
