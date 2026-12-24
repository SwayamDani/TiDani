"""The shared policy files ship inside the package."""

from __future__ import annotations

from swarm_contracts.data import clearance_vectors, file_classes


def test_clearance_vectors_load() -> None:
    assert clearance_vectors()["max_level"] == "ZZ"


def test_file_classes_load() -> None:
    policy = file_classes()
    assert "whole_file_only" in policy
    assert "reasons" in policy
