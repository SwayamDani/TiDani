"""The logging rules: fixed messages, allowlisted fields, no exception text (P6.4)."""

from __future__ import annotations

import logging
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

from swarm_contracts.logs import (
    LIBRARY_MESSAGE,
    InterceptHandler,
    log_call_violations,
    log_format,
    log_patcher,
)

SECRET = "CANARY-logs-31aa"
FIELDS = frozenset({"session_id", "count", "code"})


def _record(**extra: Any) -> dict[str, Any]:
    return {"extra": dict(extra), "name": "services.rag", "exception": None}


def test_the_patcher_keeps_allowlisted_short_scalars() -> None:
    record = _record(session_id="s-1", count=3, prompt=SECRET, code="x" * 65, nodes=[1])
    log_patcher(FIELDS)(record)
    assert record["extra"] == {"_fields": {"session_id": "s-1", "count": 3}, "_component": "rag"}


def test_an_exception_becomes_its_type_and_frames() -> None:
    try:
        raise ValueError(SECRET)
    except ValueError:
        info = sys.exc_info()
    record = _record()
    record["exception"] = SimpleNamespace(type=info[0], value=info[1], traceback=info[2])
    log_patcher(FIELDS)(record)
    fields = record["extra"]["_fields"]
    assert fields["error_type"] == "ValueError"
    assert fields["trace"].startswith("test_logs.py:")
    assert SECRET not in repr(record["extra"])


def test_the_format_never_prints_the_exception_and_escapes_values() -> None:
    record = {"extra": {"_fields": {"code": "a{b}<c>"}, "_component": "rag"}}
    line = log_format(record)
    assert "{exception}" not in line
    assert "code=a{{b}}\\<c>" in line
    assert line.endswith("\n")


class _FakeLogger:
    def __init__(self) -> None:
        self.lines: list[tuple[Any, str, dict[str, Any]]] = []
        self._bound: dict[str, Any] = {}

    def level(self, name: str) -> SimpleNamespace:
        return SimpleNamespace(name=name)

    def bind(self, **fields: Any) -> _FakeLogger:
        self._bound = fields
        return self

    def opt(self, **_: Any) -> _FakeLogger:
        return self

    def log(self, level: Any, message: str) -> None:
        self.lines.append((level, message, self._bound))


def _emit(handler: logging.Handler, name: str, msg: str, *args: Any) -> None:
    handler.emit(logging.LogRecord(name, logging.INFO, "f.py", 1, msg, args or None, None))


def test_a_library_record_keeps_its_template_not_its_arguments() -> None:
    fake = _FakeLogger()
    handler = InterceptHandler(fake, dropped=frozenset({"uvicorn.access"}))
    _emit(handler, "uvicorn.error", '%s - "WebSocket %s" [accepted]', "10.0.0.1:5", f"/relay/ws?token={SECRET}")
    _emit(handler, "uvicorn.error", "Application startup complete.")
    _emit(handler, "httpx", f"HTTP Request to /users/{SECRET}")
    _emit(handler, "uvicorn.access", "%s %s", "GET", f"/users/{SECRET}")
    assert [m for _, m, _ in fake.lines] == [
        '%s - "WebSocket %s" [accepted]', "Application startup complete.", LIBRARY_MESSAGE,
    ]
    assert SECRET not in repr(fake.lines)
    assert fake.lines[0][2] == {"component": "uvicorn", "logger_name": "uvicorn.error"}


def test_the_call_site_rule(tmp_path: Path) -> None:
    (tmp_path / "ok.py").write_text(
        "logger.info('relay: connected')\n"
        "logger.bind(session_id=s, count=2).warning('rag: a node failed')\n"
        "logger.opt(exception=exc).error('synthesis failed')\n"
        "other.info('not a logger', x)\n",
        encoding="utf-8",
    )
    (tmp_path / "bad.py").write_text(
        "logger.info('session {}', sid)\n"
        "logger.info(f'prompt {prompt}')\n"
        "logger.warning('failed: %s' % exc)\n"
        "logger.bind(prompt=p).info('x')\n"
        "logger.bind(**fields).info('x')\n"
        "logger.info('x', session_id=s)\n"
        "logger.patch(f).info('x')\n"
        "logger.opt(depth=1).info('x')\n"
        "logger.info('rate is 5%')\n",
        encoding="utf-8",
    )
    problems = log_call_violations(tmp_path, FIELDS)
    assert all(p.startswith("bad.py:") for p in problems)
    assert sorted({int(p.split(":")[1]) for p in problems}) == list(range(1, 10))
