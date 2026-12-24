"""What the orchestrator asks of a node, and what comes back.

A :class:`RetrieveRequest` carries **no clearance**. The level a node filters
at comes only from the signed grant that travels next to it, so nothing in the
request body can raise access.
"""

from __future__ import annotations

import re
from typing import Annotated, Any, Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator

from swarm_contracts.clearance import Clearance
from swarm_contracts.ids import NodeIdField
from swarm_contracts.limits import (
    MAX_CHUNK_CHARS,
    MAX_ENTITIES,
    MAX_ENTITY_CHARS,
    MAX_QUERY_CHARS,
    MAX_SNIPPET_CHARS,
    MAX_SOURCE_MENTIONS,
    MAX_SOURCE_NAME_CHARS,
    MAX_SQL_CHARS,
    MAX_TOP_K,
)

Vertical = Literal["text", "code", "tabular"]
# A node's verdict on a whole search (RFC 0002 §7, decision 11): ``match`` (something here is a
# match on its own), ``weak`` (nothing is, but the question is on a topic this node holds: the
# results are candidates for the cloud's reranker to judge) or ``no_match`` (nothing here is on
# the question's topic: an ``ok`` answer with no results).
MatchState = Literal["match", "weak", "no_match"]
# One result's verdict, in ``RetrievedChunk.metadata["match"]`` (text, code and schema cards).
ResultMatch = Literal["match", "weak"]
QueryType = Literal["search", "broad", "keyword", "aggregate"]
SourceName = Annotated[str, Field(min_length=1, max_length=MAX_SOURCE_NAME_CHARS)]


class _Frozen(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")


class SchemaOptions(_Frozen):
    """How much of a node's tabular schema to return."""

    # Every table and column, not only those relevant to the query.
    full: bool = False
    # Include sample cell values. Off by default: the schema then carries column
    # types and archetypes only, so no row data reaches the LLM through it.
    sample_values: bool = False


class RetrieveRequest(_Frozen):
    """One retrieval against one node.

    ``mode``:

    * ``search`` — chunks matching ``query``, narrowed to ``source_mentions``
      when given.
    * ``schema`` — the node's tabular schema, as one chunk.
    * ``sql`` — run ``sql`` against the node's tables.
    * ``sources`` — the names of the ``top_k`` documents a search for ``query``
      at the grant's level ranks highest (``RetrieveResult.source_names``), so
      never one the caller cannot read. A query is required: there is no
      listing of every name.

    ``source_mentions`` are file names found in the prompt; the node resolves
    them against its own documents (an exact name pins, a close one boosts).
    """

    # ``_mode_matches_fields`` is not expressible in JSON Schema; ``x-refine`` names the
    # hand-written TypeScript twin (cloud/packages/contracts/src/refinements.ts).
    model_config = ConfigDict(frozen=True, extra="forbid", json_schema_extra={"x-refine": "RetrieveRequest"})

    mode: Literal["search", "schema", "sql", "sources"] = "search"
    query: Annotated[str, Field(max_length=MAX_QUERY_CHARS)]
    top_k: Annotated[int, Field(ge=1, le=MAX_TOP_K)] = 5
    query_type: QueryType = "search"
    verticals: Annotated[list[Vertical], Field(min_length=1, max_length=3)] = ["text", "code", "tabular"]
    intent: Annotated[str, Field(max_length=200)] | None = None
    entities: Annotated[dict[Annotated[str, Field(max_length=100)], Annotated[str, Field(max_length=MAX_ENTITY_CHARS)]],
                        Field(max_length=MAX_ENTITIES)] = {}
    # Document names to narrow a search to, matched against the node's own names.
    source_mentions: Annotated[list[SourceName], Field(max_length=MAX_SOURCE_MENTIONS)] = []
    sql: Annotated[str, Field(min_length=1, max_length=MAX_SQL_CHARS)] | None = None
    schema_opts: SchemaOptions | None = None

    @model_validator(mode="after")
    def _mode_matches_fields(self) -> RetrieveRequest:
        if (self.mode == "sql") != (self.sql is not None):
            raise ValueError("sql is required in sql mode and forbidden otherwise")
        if self.schema_opts is not None and self.mode != "schema":
            raise ValueError("schema_opts is only valid in schema mode")
        if self.mode == "sources" and not self.query.strip():
            raise ValueError("sources mode needs a query: names come only from a search at the grant's level")
        return self


class RetrievedChunk(_Frozen):
    """One result from a node.

    It says nothing about which node produced it: the server stamps the node
    id on the enclosing ``retrieve.result`` from the channel the answer came
    in on, so a node cannot claim to be another node.

    ``source`` names the document **relative to the folder the owner shared**, never
    absolutely (RFC 0002 §10): ``<folder label>/<path under it>``, ``/``-separated, where the
    label is the shared folder's own name, or ``~`` when the shared folder is the home
    directory or above it (an absolute path such as ``/home/<user>/...`` names the user).
    Older nodes sent absolute paths: :func:`display_source` is what the cloud keeps of one.

    ``metadata["match"]``, when present, is the node's verdict on this one result
    (:data:`ResultMatch`, read with :func:`result_match`). It stays in the open metadata rather
    than a typed field: schema cards carry it in their own closed metadata
    (``swarm_contracts.tabular``), and a node that predates it simply leaves it out.
    """

    text: Annotated[str, Field(max_length=MAX_CHUNK_CHARS)]
    score: float
    source: SourceName
    chunk_id: Annotated[str, Field(min_length=1, max_length=200)]
    level: Clearance
    vertical: Vertical
    metadata: dict[str, Any] = {}


def result_match(metadata: dict[str, Any]) -> ResultMatch | None:
    """``metadata["match"]`` if it is one of :data:`ResultMatch`; anything else is unknown (None)."""
    value = metadata.get("match")
    return value if value in ("match", "weak") else None


_WINDOWS_DRIVE = re.compile(r"^[A-Za-z]:[\\/]")
# Folders whose child is a user's home folder, by convention.
_HOME_PARENTS = frozenset({"home", "Users", "users"})


def _is_absolute(source: str) -> bool:
    return source.startswith(("/", "\\")) or _WINDOWS_DRIVE.match(source) is not None


def _is_home_or_above(root: list[str]) -> bool:
    """``root`` (components, no drive) is the filesystem root, a home folder, or a folder above one."""
    if len(root) == 0:
        return True
    if len(root) == 1:
        return root[0] in _HOME_PARENTS or root[0] == "root"
    return len(root) == 2 and root[0] in _HOME_PARENTS


def display_source(source: str, rel_path: str | None = None) -> str:
    r"""What the cloud keeps of a result's ``source``: a relative one as sent, an absolute one cut.

    An absolute path (from a node that predates relative sources) becomes ``<label>/<rel_path>``
    when ``rel_path`` (the result's ``metadata["path"]``) is its tail, the label being the
    folder above ``rel_path``, or ``~`` when that folder is the filesystem root, a home folder
    (``/home/<user>``, ``/Users/<user>``, ``C:\Users\<user>``, ``/root``) or above one;
    otherwise only the file name. Pinned by ``data/vectors/sources.json`` for the TypeScript twin.
    """
    if not _is_absolute(source):
        return source
    parts = [p for p in re.split(r"[\\/]+", source) if p != ""]
    if _WINDOWS_DRIVE.match(source) is not None:
        parts = parts[1:]
    rel = [p for p in re.split(r"[\\/]+", rel_path or "") if p != ""]
    if rel and len(rel) <= len(parts) and parts[len(parts) - len(rel):] == rel:
        root = parts[: len(parts) - len(rel)]
        return "/".join(["~" if _is_home_or_above(root) else root[-1], *rel])
    return parts[-1] if parts else "unknown"


class SourceRef(_Frozen):
    """A citation: which chunk on which node supported an answer.

    The snippet goes to the live client only. What the server stores is the
    reference without it, so stored history never holds retrieved text.
    """

    node_id: NodeIdField
    source: SourceName
    chunk_id: Annotated[str, Field(min_length=1, max_length=200)]
    level: Clearance
    score: float = 0.0
    snippet: Annotated[str, Field(max_length=MAX_SNIPPET_CHARS)] | None = None

    def without_snippet(self) -> SourceRef:
        return self.model_copy(update={"snippet": None})
