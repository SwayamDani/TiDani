"""Identifier types.

Every identifier that crosses a service boundary is a UUID string, and each
kind gets its own type so that passing a node id where an org id belongs is a
type error rather than a cross-tenant bug. In pydantic models the ``*Field``
aliases also validate the UUID format on the way in, and say so in the JSON
Schema (``format: uuid``) so the generated TypeScript validates it too.
"""

from __future__ import annotations

import uuid
from typing import Annotated, NewType

from pydantic import AfterValidator, WithJsonSchema

OrgId = NewType("OrgId", str)
UserId = NewType("UserId", str)
NodeId = NewType("NodeId", str)
SessionId = NewType("SessionId", str)
RequestId = NewType("RequestId", str)


def _uuid_string(value: str) -> str:
    """Return the canonical lower-case form of a UUID string, or raise ValueError."""
    return str(uuid.UUID(value))


_UUID_SCHEMA = WithJsonSchema({"type": "string", "format": "uuid"})

OrgIdField = Annotated[OrgId, AfterValidator(_uuid_string), _UUID_SCHEMA]
UserIdField = Annotated[UserId, AfterValidator(_uuid_string), _UUID_SCHEMA]
NodeIdField = Annotated[NodeId, AfterValidator(_uuid_string), _UUID_SCHEMA]
SessionIdField = Annotated[SessionId, AfterValidator(_uuid_string), _UUID_SCHEMA]
RequestIdField = Annotated[RequestId, AfterValidator(_uuid_string), _UUID_SCHEMA]
