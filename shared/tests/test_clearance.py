"""Clearance is pinned to the canonical vectors and is strict about input."""

from __future__ import annotations

import pytest
from pydantic import BaseModel, ValidationError

from swarm_contracts import MAX_CLEARANCE, MIN_CLEARANCE, Clearance, InvalidClearanceError
from swarm_contracts.data import clearance_vectors

_VECTORS = clearance_vectors()


@pytest.mark.parametrize(("level", "score"), sorted(_VECTORS["scores"].items()))
def test_scores_match_the_vectors(level: str, score: int) -> None:
    assert Clearance.parse(level).score == score


@pytest.mark.parametrize(("lower", "higher"), [tuple(pair) for pair in _VECTORS["ordering"]])
def test_ordering_matches_the_vectors(lower: str, higher: str) -> None:
    assert Clearance(lower) < Clearance(higher)


@pytest.mark.parametrize(("raw", "score"), sorted((k, v) for k, v in _VECTORS["normalises"].items() if k.strip()))
def test_case_and_surrounding_whitespace_normalise(raw: str, score: int) -> None:
    assert Clearance.parse(raw).score == score


def test_bounds() -> None:
    assert Clearance(_VECTORS["min_level"]) == MIN_CLEARANCE
    assert Clearance(_VECTORS["max_level"]) == MAX_CLEARANCE
    assert MAX_CLEARANCE.score == 701


@pytest.mark.parametrize("bad", ["", "   ", "ZZZ", "A1", "1", "Ä", "A B", "AAA", "-"])
def test_malformed_levels_are_rejected(bad: str) -> None:
    """Unlike the old score functions, nothing malformed quietly becomes A."""
    with pytest.raises(InvalidClearanceError):
        Clearance.parse(bad)


@pytest.mark.parametrize("bad", _VECTORS["rejects"], ids=ascii)
def test_vector_rejects(bad: str) -> None:
    """Non-ASCII letters that upper-case into A-Z, and non-ASCII whitespace, are not levels (N25)."""
    with pytest.raises(InvalidClearanceError):
        Clearance.parse(bad)


def test_not_lexicographic() -> None:
    assert Clearance("AC") < Clearance("B")
    assert Clearance("Z") < Clearance("ZA")


def test_value_semantics() -> None:
    assert Clearance("ac") == Clearance("AC")
    assert len({Clearance("b"), Clearance("B ")}) == 1
    assert str(Clearance(" zz")) == "ZZ"
    with pytest.raises(AttributeError):
        Clearance("A")._score = 5


class _Model(BaseModel):
    level: Clearance


def test_pydantic_round_trip() -> None:
    m = _Model.model_validate({"level": "ab"})
    assert m.level == Clearance("AB")
    assert m.model_dump(mode="json") == {"level": "AB"}
    assert _Model.model_validate_json(m.model_dump_json()).level == Clearance("AB")


def test_pydantic_rejects_garbage() -> None:
    with pytest.raises(ValidationError):
        _Model.model_validate({"level": "ZZZ"})
    with pytest.raises(ValidationError):
        _Model.model_validate({"level": 3})


def test_copies_and_pickles_are_the_same_value() -> None:
    import copy
    import pickle

    level = Clearance("AC")
    assert copy.copy(level) is level
    assert copy.deepcopy({"l": level})["l"] is level
    assert pickle.loads(pickle.dumps(level)) == level
