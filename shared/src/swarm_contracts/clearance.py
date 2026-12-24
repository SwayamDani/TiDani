"""Clearance levels: the one type every service uses to talk about access.

The ladder is two-dimensional — a tier letter A–Z, optionally followed by a
sub-level letter A–Z — and is ordered by score, never by string comparison:
``"AC"`` (3) sits far below ``"B"`` (27). ``shared/src/swarm_contracts/data/clearance_vectors.json`` is
the canonical definition; ``tests/test_clearance.py`` pins this module to it.

:meth:`Clearance.parse` is strict. It normalises case and surrounding ASCII
whitespace (as the vectors file specifies) but rejects everything else —
including the empty string, which older score functions silently read as
``"A"``. A level that cannot be parsed is a bug at the call site, and treating
it as *some* level is how a typo turns into an access decision.
"""

from __future__ import annotations

import re
from functools import total_ordering
from typing import Any

from pydantic import GetCoreSchemaHandler
from pydantic_core import CoreSchema, core_schema

# ASCII only, checked before upper-casing: ``str.upper()`` turns "ß" into "SS" and "ı" into
# "I", and ``str.strip()`` drops characters like "\x1c", so either order lets a non-letter
# become a level (REMEDIATION_PLAN.md N25). The vectors' ``rejects`` list pins this.
_LEVEL_RE = re.compile(r"[\t\n\v\f\r ]*([A-Za-z]{1,2})[\t\n\v\f\r ]*")
_TIER_WIDTH = 27  # a bare tier letter plus 26 sub-levels


class InvalidClearanceError(ValueError):
    """Raised when a string is not a clearance level."""


@total_ordering
class Clearance:
    """A clearance level such as ``"A"``, ``"AC"`` or ``"ZZ"``. Immutable, ordered by score."""

    __slots__ = ("_level", "_score")

    _level: str
    _score: int

    def __init__(self, level: str) -> None:
        match = _LEVEL_RE.fullmatch(level) if isinstance(level, str) else None
        if match is None:
            raise InvalidClearanceError(f"not a clearance level: {level!r}")
        normalised = match.group(1).upper()
        tier = ord(normalised[0]) - ord("A")
        sub = ord(normalised[1]) - ord("A") + 1 if len(normalised) == 2 else 0
        object.__setattr__(self, "_level", normalised)
        object.__setattr__(self, "_score", tier * _TIER_WIDTH + sub)

    @classmethod
    def parse(cls, level: str) -> Clearance:
        """Parse a level, raising :class:`InvalidClearanceError` for anything malformed."""
        return cls(level)

    @property
    def score(self) -> int:
        """Position on the ladder: ``A`` is 0, ``ZZ`` is 701."""
        return self._score

    @property
    def level(self) -> str:
        """The canonical (upper-case) spelling."""
        return self._level

    def __setattr__(self, name: str, value: object) -> None:
        raise AttributeError("Clearance is immutable")

    # Immutable, so a copy is the value itself; pickling rebuilds it through ``__init__``.
    def __copy__(self) -> Clearance:
        return self

    def __deepcopy__(self, memo: dict[int, object]) -> Clearance:
        return self

    def __reduce__(self) -> tuple[type[Clearance], tuple[str]]:
        return (Clearance, (self._level,))

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, Clearance):
            return NotImplemented
        return self._score == other._score

    def __lt__(self, other: Clearance) -> bool:
        if not isinstance(other, Clearance):
            return NotImplemented
        return self._score < other._score

    def __hash__(self) -> int:
        return hash(self._score)

    def __str__(self) -> str:
        return self._level

    def __repr__(self) -> str:
        return f"Clearance({self._level!r})"

    @classmethod
    def __get_pydantic_core_schema__(cls, source: Any, handler: GetCoreSchemaHandler) -> CoreSchema:
        """Accept a string (or a Clearance) on input; always serialise to the string."""
        from_str = core_schema.no_info_plain_validator_function(_coerce)
        return core_schema.json_or_python_schema(
            json_schema=core_schema.chain_schema([core_schema.str_schema(), from_str]),
            python_schema=from_str,
            serialization=core_schema.plain_serializer_function_ser_schema(str),
        )

    @classmethod
    def __get_pydantic_json_schema__(cls, schema: CoreSchema, handler: Any) -> dict[str, Any]:
        # The pattern is documentation; ``format`` tells the TypeScript generator to use its own
        # Clearance, which normalises exactly as :meth:`parse` does (pinned by the vectors).
        return {
            "type": "string",
            "format": "swarm-clearance",
            "pattern": "^[A-Za-z]{1,2}$",
            "description": "Clearance level, A to ZZ",
        }


def _coerce(value: object) -> Clearance:
    if isinstance(value, Clearance):
        return value
    if isinstance(value, str):
        return Clearance(value)
    raise InvalidClearanceError(f"not a clearance level: {value!r}")


MIN_CLEARANCE = Clearance("A")
MAX_CLEARANCE = Clearance("ZZ")
