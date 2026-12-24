"""The places a value may be sealed at (RFC 0001 plan P4.5).

A sealed value's AAD names its ``table`` and ``column``. Those are **logical**
names, fixed in ``data/vectors/sealed_places.json``, not the SQL table that
happens to store the value. Today they match Postgres; after P4–P7 the same
values live in Durable Object SQLite under whatever schema each object has,
and they move there as ciphertext. A store that renames a table keeps sealing
and opening at the logical name, or what it moved can no longer be opened.

So the set is closed: :func:`check_place` refuses a (table, column) that is not
listed, a scope the place may not be sealed in, and a subject of the wrong
kind. ``@swarm/crypto`` keeps the same list and passes the same file.
"""

from __future__ import annotations

from dataclasses import dataclass
from functools import cache
from typing import Literal

from swarm_contracts.data import vectors

Subject = Literal["none", "user", "account"]


@dataclass(frozen=True)
class Place:
    table: str
    column: str
    scopes: frozenset[str]
    """``platform`` and/or ``org`` (any ``org:<uuid>``)."""
    subject: Subject
    """``none``: the subject is empty. ``user`` and ``account``: it names the person."""


class UnknownPlaceError(ValueError):
    """Not a place a value is sealed at, or not with this scope or subject. A bug, never input."""


@cache
def places() -> dict[tuple[str, str], Place]:
    """Every place, by ``(table, column)``."""
    return {
        (p["table"], p["column"]): Place(p["table"], p["column"], frozenset(p["scopes"]), p["subject"])
        for p in vectors("sealed_places")["places"]
    }


def place(table: str, column: str) -> Place:
    """The place ``table.column``. Raises :class:`UnknownPlaceError`."""
    found = places().get((table, column))
    if found is None:
        raise UnknownPlaceError(f"not a sealed place: {table}.{column}")
    return found


def check_place(scope: str, table: str, column: str, subject: str) -> Place:
    """The place, if a value may be sealed there in ``scope`` for ``subject``. Raises :class:`UnknownPlaceError`."""
    found = place(table, column)
    kind = "platform" if scope == "platform" else "org" if scope.startswith("org:") else ""
    if kind not in found.scopes:
        raise UnknownPlaceError(f"{table}.{column} is not sealed in scope {scope!r}")
    if (found.subject == "none") != (subject == ""):
        raise UnknownPlaceError(f"{table}.{column} takes subject kind {found.subject!r}")
    return found
