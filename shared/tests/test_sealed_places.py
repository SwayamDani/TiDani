"""The sealed places against ``data/vectors/sealed_places.json``, which ``@swarm/crypto`` passes too."""

from __future__ import annotations

from typing import Any

import pytest

from swarm_contracts.data import vectors
from swarm_contracts.sealed import UnknownPlaceError, check_place, place, places

V = vectors("sealed_places")


def test_every_place_is_listed_once() -> None:
    keys = [(p["table"], p["column"]) for p in V["places"]]
    assert len(keys) == len(set(keys)) == len(places())


@pytest.mark.parametrize("case", V["seal"], ids=lambda c: c["name"])
def test_every_seal_vector_is_at_a_place(case: dict[str, Any]) -> None:
    aad = case["aad"]
    found = check_place(aad["scope"], aad["table"], aad["column"], aad["subject"])
    assert case["dek"]["purpose"] == f"{found.table}.{found.column}"


def test_every_place_and_scope_has_a_seal_vector() -> None:
    sealed = {(c["aad"]["table"], c["aad"]["column"], c["aad"]["scope"].split(":")[0]) for c in V["seal"]}
    assert sealed == {(p.table, p.column, s) for p in places().values() for s in p.scopes}


@pytest.mark.parametrize("case", V["refuse"], ids=lambda c: c["name"])
def test_refuse(case: dict[str, Any]) -> None:
    with pytest.raises(UnknownPlaceError):
        place(case["table"], case["column"])


@pytest.mark.parametrize("case", V["wrong_shape"], ids=lambda c: c["name"])
def test_wrong_shape(case: dict[str, Any]) -> None:
    with pytest.raises(UnknownPlaceError):
        check_place(case["scope"], case["table"], case["column"], case["subject"])
