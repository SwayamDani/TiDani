"""The logging rules every Swarm service follows (REMEDIATION_PLAN.md P6.4).

A log line is a **fixed message** plus **allowlisted fields**: ids, counts,
durations and codes. It never carries a prompt, a chunk, SQL, an answer, an
email, a name, a path or an exception's text. Three things enforce that:

1. **At the call site** (:func:`log_call_violations`, run by each service's
   test suite): every call is ``logger.<level>("static text")``, optionally
   after ``logger.bind(field=...)`` with allowlisted field names and
   ``logger.opt(exception=...)``. No format arguments, f-strings or keywords.
2. **At emission** (:func:`log_patcher`): fields outside the allowlist, or
   that are not short scalars, are dropped. An exception becomes its type and
   a trace of ``file:line:function`` frames, never its message, and Loguru's
   variable-printing ``diagnose`` is off.
3. **Libraries** (:class:`InterceptHandler`): a stdlib record keeps its
   *template*, never its arguments, so ``"%s - WebSocket %s"`` is logged
   without the client or the path. A record without arguments keeps its text
   only from a library named as safe; anything else is ``"library log"``.

The module never imports Loguru: :func:`configure` is handed the service's
``logger``.
"""

from __future__ import annotations

import ast
import logging
import sys
import traceback
from collections.abc import Callable, Iterable
from pathlib import Path
from types import TracebackType
from typing import Any, TextIO

LEVELS = frozenset({"trace", "debug", "info", "success", "warning", "error", "critical", "exception"})
MAX_FIELD_STRING = 64
MAX_TRACE_FRAMES = 8
LIBRARY_MESSAGE = "library log"
# Loggers whose argument-free records are fixed text.
STATIC_LIBRARY_LOGGERS = frozenset({"uvicorn", "uvicorn.error"})
# Libraries whose records are routed through Loguru.
LIBRARY_LOGGERS = ("uvicorn", "uvicorn.error", "uvicorn.access", "fastapi", "websockets", "httpx", "httpcore",
                   "asyncpg", "alembic", "authlib", "posthog", "langfuse", "openai")


def _short_scalar(value: Any) -> bool:
    if isinstance(value, (bool, int, float)):
        return True
    return isinstance(value, str) and len(value) <= MAX_FIELD_STRING


def trace_of(tb: TracebackType | None) -> str:
    """Where an exception went: ``file:line:function`` frames, innermost last. No values."""
    frames = traceback.extract_tb(tb)[-MAX_TRACE_FRAMES:]
    return " > ".join(f"{Path(f.filename).name}:{f.lineno}:{f.name}" for f in frames)


def log_patcher(fields: frozenset[str]) -> Callable[[dict[str, Any]], None]:
    """A Loguru patcher that keeps ``fields`` only and reduces an exception to its type and frames."""

    def patch(record: dict[str, Any]) -> None:
        extra = record["extra"]
        kept = {k: v for k, v in extra.items() if k in fields and _short_scalar(v)}
        exception = record.get("exception")
        if exception is not None and exception.type is not None:
            kept["error_type"] = exception.type.__name__
            kept["trace"] = trace_of(exception.traceback)
        component = extra.get("component") or str(record.get("name") or "").rsplit(".", 1)[-1]
        record["extra"] = {"_fields": kept, "_component": str(component)[:24]}

    return patch


def _literal(text: str) -> str:
    """``text`` made safe inside a Loguru format template."""
    return text.replace("{", "{{").replace("}", "}}").replace("<", r"\<")


def log_format(record: dict[str, Any]) -> str:
    """``time | level | component | message | key=value ...``. Never the exception."""
    extra = record["extra"]
    fields = " ".join(f"{k}={v}" for k, v in extra.get("_fields", {}).items())
    line = f"{{time:YYYY-MM-DD HH:mm:ss}} | {{level:<7}} | {_literal(extra.get('_component', '')):<13} | {{message}}"
    return line + (f" | {_literal(fields)}" if fields else "") + "\n"


class InterceptHandler(logging.Handler):
    """Routes stdlib records through Loguru: a template without its arguments, never its values."""

    def __init__(self, logger: Any, static_loggers: frozenset[str] = STATIC_LIBRARY_LOGGERS,
                 dropped: frozenset[str] = frozenset()) -> None:
        super().__init__()
        self._logger = logger
        self._static = static_loggers
        self._dropped = dropped

    def emit(self, record: logging.LogRecord) -> None:
        if record.name in self._dropped:
            return
        if record.args:
            message = str(record.msg)  # the template: the arguments are where the data is
        elif record.name in self._static:
            message = record.getMessage()
        else:
            message = LIBRARY_MESSAGE
        try:
            level: str | int = self._logger.level(record.levelname).name
        except ValueError:
            level = record.levelno
        self._logger.bind(component=record.name.split(".")[0], logger_name=record.name[:MAX_FIELD_STRING]).opt(
            exception=record.exc_info).log(level, message)


def configure(
    logger: Any, *, level: str, fields: frozenset[str], sink: TextIO | None = None,
    dropped_loggers: Iterable[str] = (),
) -> None:
    """Send every log line to stdout, as a fixed message and allowlisted fields."""
    logger.remove()
    logger.configure(patcher=log_patcher(fields | {"logger_name"}))
    logger.add(sink or sys.stdout, level=level.upper(), format=log_format, colorize=False,
               backtrace=False, diagnose=False)
    handler = InterceptHandler(logger, dropped=frozenset(dropped_loggers))
    logging.basicConfig(handlers=[handler], level=0, force=True)
    for name in LIBRARY_LOGGERS:
        library = logging.getLogger(name)
        library.handlers = [handler]
        library.propagate = False


# ── The call-site rule ────────────────────────────────────────────────────


def _receiver(node: ast.expr) -> tuple[str | None, list[ast.Call]]:
    """The name a logger call chain starts from, and the ``bind``/``opt`` calls on the way."""
    chain: list[ast.Call] = []
    while isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
        chain.append(node)
        node = node.func.value
    return (node.id if isinstance(node, ast.Name) else None), chain


def log_call_violations(root: Path, fields: frozenset[str], logger_name: str = "logger") -> list[str]:
    """Every log call under ``root`` that breaks the rule, as ``path:line: why``."""
    problems: list[str] = []
    for path in sorted(root.rglob("*.py")):
        tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
        for node in ast.walk(tree):
            if not (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                    and node.func.attr in LEVELS):
                continue
            name, chain = _receiver(node.func.value)
            if name != logger_name:
                continue
            where = f"{path.relative_to(root).as_posix()}:{node.lineno}"
            if node.keywords or len(node.args) != 1:
                problems.append(f"{where}: a log call takes one static message and nothing else")
                continue
            message = node.args[0]
            if not (isinstance(message, ast.Constant) and isinstance(message.value, str)):
                problems.append(f"{where}: the message must be a string literal")
            elif "{" in message.value or "%" in message.value:
                problems.append(f"{where}: the message must not be a template")
            for call in chain:
                method = call.func.attr if isinstance(call.func, ast.Attribute) else ""
                if method == "opt":
                    if any(k.arg != "exception" for k in call.keywords) or call.args:
                        problems.append(f"{where}: opt() may only pass exception=")
                elif method == "bind":
                    if call.args:
                        problems.append(f"{where}: bind() takes named fields only")
                    for keyword in call.keywords:
                        if keyword.arg is None:
                            problems.append(f"{where}: bind(**...) hides its field names")
                        elif keyword.arg not in fields:
                            problems.append(f"{where}: field {keyword.arg!r} is not in the allowlist")
                else:
                    problems.append(f"{where}: only bind() and opt() may precede the level")
    return problems
