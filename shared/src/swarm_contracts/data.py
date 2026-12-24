"""The JSON policy files every service shares, loaded from inside this package.

They used to be read by path (``parents[3] / "shared" / ...``), which only
works in a source checkout: the server's container and the frozen aligner had
no ``shared/`` directory, so both silently fell back to a permissive default.
Shipping them as package data means any install of ``swarm_contracts``
carries them.
"""

from __future__ import annotations

import json
from functools import cache
from importlib import resources
from typing import Any


def _load(*path: str) -> dict[str, Any]:
    text = resources.files("swarm_contracts").joinpath("data", *path).read_text(encoding="utf-8")
    data: dict[str, Any] = json.loads(text)
    return data


@cache
def clearance_vectors() -> dict[str, Any]:
    """The canonical clearance ordering (``data/clearance_vectors.json``)."""
    return _load("clearance_vectors.json")


@cache
def file_classes() -> dict[str, Any]:
    """Which file formats can be classified by line range (``data/file_classes.json``)."""
    return _load("file_classes.json")


@cache
def indexed_extensions() -> frozenset[str]:
    """Every file extension a node indexes (``file_classes.json`` → ``indexed``), lower case with the dot."""
    groups: dict[str, list[str]] = file_classes()["indexed"]
    return frozenset(ext.lower() for exts in groups.values() for ext in exts)


@cache
def frame_vectors() -> dict[str, Any]:
    """Frames pydantic and the generated TypeScript must judge alike (``data/vectors/frames.json``)."""
    return _load("vectors", "frames.json")


@cache
def vectors(name: str) -> dict[str, Any]:
    """A cross-language vector file, ``data/vectors/<name>.json``: Python and TypeScript tests both pass it."""
    return _load("vectors", f"{name}.json")
