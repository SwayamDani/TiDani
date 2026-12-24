"""What a node's tabular results carry in ``RetrievedChunk.metadata`` (RFC 0002 §8.2, decision 4).

Spreadsheet questions are answered by SQL the cloud model writes and the node validates and
runs (``RetrieveRequest.mode == "sql"``). Three kinds of tabular chunk travel back, each told
apart by ``metadata["kind"]``:

* ``schema_card`` — one table's bounded description, from a ``search`` over the ``tabular``
  vertical. ``text`` is the rendered card; ``warnings`` repeats its warning lines as data.
* ``sql_result`` — the rows of a statement the node accepted and ran, with provenance.
* ``sql_error`` — the statement was refused by the validator, failed in DuckDB, or ran past
  its deadline, or reads a file that changed since it was indexed. ``error`` is the node's
  message; nothing ran when ``error_kind`` is ``rejected`` or ``stale``.

``RetrievedChunk.metadata`` stays an open object on the wire (the frames do not change): these
models are what a node *emits* and what the cloud *reads*, pinned to
``data/vectors/tabular_metadata.json`` for the Python, TypeScript and Rust sides alike. The
cloud reads defensively: a field missing from an older node is treated as absent, never guessed.

Everything here is user data in transit — table and column names, sample values, rows and
the SQL. No service logs it, stores it beyond the request, or sends it to error reporting.
"""

from __future__ import annotations

from typing import Annotated, Any, Literal

from pydantic import BaseModel, ConfigDict, Field

from swarm_contracts.limits import MAX_SOURCE_NAME_CHARS, MAX_SQL_CHARS
from swarm_contracts.retrieve import ResultMatch

# A table's warnings, as the node's tabular store bounds them (CardOptions).
MAX_TABLE_WARNINGS = 8
MAX_WARNING_CHARS = 240
# The node's own caps on a result (tabular QueryOptions defaults): the cloud asks for fewer.
MAX_RESULT_ROWS = 200
MAX_ERROR_CHARS = 2_000

Warning = Annotated[str, Field(min_length=1, max_length=MAX_WARNING_CHARS)]
TableName = Annotated[str, Field(min_length=1, max_length=200, pattern=r"^[A-Za-z0-9_]+$")]
Cell = str | int | float | bool | None


class _Frozen(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")


class SchemaCardMetadata(_Frozen):
    """A ``schema_card`` chunk's metadata. ``text`` holds the rendered card."""

    kind: Literal["schema_card"]
    # The file, relative to its source root.
    path: Annotated[str, Field(min_length=1, max_length=MAX_SOURCE_NAME_CHARS)]
    table: TableName
    sheet: Annotated[str, Field(max_length=MAX_SOURCE_NAME_CHARS)] | None = None
    warnings: Annotated[list[Warning], Field(max_length=MAX_TABLE_WARNINGS)] = []
    # The node's verdict on the search hit that named this table (``RetrievedChunk``): ``weak``
    # cards are candidates the SQL model may decline. Absent from a node that predates it.
    match: ResultMatch | None = None


class TableProvenance(_Frozen):
    """One table a result read: where it came from, and what its normalisation assumed."""

    table: TableName
    rel_path: Annotated[str, Field(min_length=1, max_length=MAX_SOURCE_NAME_CHARS)]
    sheet: Annotated[str, Field(max_length=MAX_SOURCE_NAME_CHARS)] | None = None
    warnings: Annotated[list[Warning], Field(max_length=MAX_TABLE_WARNINGS)] = []


class SqlResultMetadata(_Frozen):
    """A ``sql_result`` chunk's metadata: the rows as data, and how complete they are."""

    kind: Literal["sql_result"]
    columns: Annotated[list[Annotated[str, Field(max_length=MAX_SOURCE_NAME_CHARS)]], Field(max_length=1_024)]
    rows: Annotated[list[list[Cell]], Field(max_length=MAX_RESULT_ROWS)]
    # Rows in the whole result, when known; null when a cap cut it and the count failed.
    total_rows: Annotated[int, Field(ge=0)] | None
    # Which cap cut the rows, if any.
    truncated: Literal["rows", "bytes"] | None = None
    # The statement as the node ran it: rendered from its own parse, with its own LIMIT.
    sql_executed: Annotated[str, Field(min_length=1, max_length=MAX_SQL_CHARS * 2)]
    tables: Annotated[list[TableProvenance], Field(max_length=64)] = []


class SqlErrorMetadata(_Frozen):
    """A ``sql_error`` chunk's metadata: why the statement gave no rows."""

    kind: Literal["sql_error"]
    error: Annotated[str, Field(min_length=1, max_length=MAX_ERROR_CHARS)]
    # rejected: the validator refused it and nothing ran; failed: DuckDB reported an error;
    # timeout: interrupted at the node's deadline; stale: a file it reads changed since it was
    # indexed, nothing ran, and the node has queued the file for re-indexing (the statement was
    # not wrong: no repair).
    error_kind: Literal["rejected", "failed", "timeout", "stale"]


TabularMetadata = Annotated[
    SchemaCardMetadata | SqlResultMetadata | SqlErrorMetadata, Field(discriminator="kind"),
]


def parse_tabular_metadata(metadata: dict[str, Any]) -> SchemaCardMetadata | SqlResultMetadata | SqlErrorMetadata:
    """``metadata`` as one of the three tabular kinds, or ``ValidationError``."""
    from pydantic import TypeAdapter

    adapter: TypeAdapter[SchemaCardMetadata | SqlResultMetadata | SqlErrorMetadata] = TypeAdapter(TabularMetadata)
    return adapter.validate_python(metadata)
