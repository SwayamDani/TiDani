"""What may leave a Swarm process for an error tracker or analytics: an allowlist.

Every component that reports to Sentry (server, orchestrator, aligner) passes
:func:`sentry_options` to ``sentry_sdk.init``. The hooks keep a fixed set of
fields and drop everything else, so a new SDK field, integration or exception
type cannot carry content out by default (REMEDIATION_PLAN.md P6.1, P6.3):

- **Exceptions** keep their type, module and stack frames, never their message
  (an LLM, HTTP or database error message can quote a prompt, a row or a URL
  with a token in it). The message becomes the error's code, when it has one.
- **Log events** keep where they were logged (logger, function, line), never
  their text.
- **Requests** keep the method only. The route template is the event's
  ``transaction`` (``/users/{email}/teams``); the path itself can hold an
  email, and the query string a token.
- **Breadcrumbs** keep their type, category, level and time, plus an HTTP
  method and status code. No message, no URL, no data.
- **Spans** keep their operation and status. Descriptions are kept only for
  operations whose description is code, and query strings are stripped.
- ``extra``, ``user`` and local variables never leave.

:func:`pseudonym` is the one way an account id appears in analytics: an HMAC
under a key the analytics provider never holds.

This module imports nothing from ``sentry_sdk``: it works on the plain dicts
the SDK hands to its hooks, so it can be tested without one.
"""

from __future__ import annotations

import hashlib
import hmac
from typing import Any
from urllib.parse import urlsplit, urlunsplit

Event = dict[str, Any]
Hint = dict[str, Any]

# Top-level event keys that may leave. Anything else is dropped.
EVENT_KEYS = frozenset({
    "event_id", "timestamp", "start_timestamp", "platform", "level", "logger", "transaction",
    "transaction_info", "release", "dist", "environment", "exception", "threads",
    "contexts", "tags", "breadcrumbs", "sdk", "fingerprint", "logentry", "request", "type", "spans",
    "measurements",
})
# Context blocks that describe the runtime, never the data.
CONTEXT_KEYS = frozenset({"runtime", "os", "trace", "device", "app"})
TAG_KEYS = frozenset({"component", "environment", "error_code", "transaction", "mechanism", "level"})
BREADCRUMB_KEYS = frozenset({"type", "category", "level", "timestamp"})
BREADCRUMB_DATA_KEYS = frozenset({"method", "status_code"})
FRAME_KEYS = frozenset({
    "filename", "abs_path", "function", "module", "lineno", "colno", "in_app",
    "context_line", "pre_context", "post_context", "platform",
})
SPAN_KEYS = frozenset({
    "span_id", "trace_id", "parent_span_id", "op", "description", "status", "start_timestamp",
    "timestamp", "same_process_as_parent", "origin",
})
# Span operations whose description is code (a route, a function, a SQL
# template with parameters), not data.
SPAN_DESCRIBED_OPS = frozenset({"http.server", "http.client", "db", "db.query", "function", "middleware.starlette",
                                "middleware.starlette.receive", "middleware.starlette.send", "websocket.server"})
# Error attributes that hold a code, in the order they are tried.
CODE_ATTRIBUTES = ("code", "error_code", "sqlstate", "status_code")


def _error_code(exc: BaseException) -> str:
    """A short, content-free code for ``exc``, or ``""``."""
    for attribute in CODE_ATTRIBUTES:
        value = getattr(exc, attribute, None)
        value = getattr(value, "value", value)  # an Enum's value
        if isinstance(value, (int, str)) and not isinstance(value, bool) and len(str(value)) <= 64:
            return f"{attribute}={value}"
    response = getattr(exc, "response", None)
    status = getattr(response, "status_code", None)
    if isinstance(status, int):
        return f"status_code={status}"
    return ""


def _chain(exc: BaseException | None) -> list[BaseException]:
    """``exc`` and its causes, oldest first: the order Sentry lists them in."""
    seen: list[BaseException] = []
    while exc is not None and all(exc is not e for e in seen):
        seen.append(exc)
        exc = exc.__cause__ or exc.__context__
    return list(reversed(seen))


def _strip_query(url: Any) -> str:
    if not isinstance(url, str):
        return ""
    parts = urlsplit(url)
    return urlunsplit((parts.scheme, parts.netloc.rpartition("@")[2], parts.path, "", ""))


def _frames(stacktrace: Any) -> dict[str, Any] | None:
    if not isinstance(stacktrace, dict):
        return None
    frames = [
        {k: v for k, v in frame.items() if k in FRAME_KEYS}
        for frame in stacktrace.get("frames") or [] if isinstance(frame, dict)
    ]
    return {"frames": frames}


def _exceptions(block: Any, hint: Hint) -> dict[str, Any] | None:
    if not isinstance(block, dict):
        return None
    exc_info = hint.get("exc_info")
    chain = _chain(exc_info[1] if isinstance(exc_info, tuple) and len(exc_info) == 3 else None)
    values = []
    for i, value in enumerate(block.get("values") or []):
        if not isinstance(value, dict):
            continue
        matched = chain[i] if i < len(chain) and type(chain[i]).__name__ == value.get("type") else None
        kept: dict[str, Any] = {
            "type": value.get("type"),
            "module": value.get("module"),
            "value": _error_code(matched) if matched is not None else "",
        }
        mechanism = value.get("mechanism")
        if isinstance(mechanism, dict):
            kept["mechanism"] = {k: mechanism[k] for k in ("type", "handled", "exception_id", "parent_id",
                                                          "is_exception_group") if k in mechanism}
        stacktrace = _frames(value.get("stacktrace"))
        if stacktrace is not None:
            kept["stacktrace"] = stacktrace
        values.append(kept)
    return {"values": values}


def _logentry(event: Event, hint: Hint) -> dict[str, str]:
    """Where a log event was logged, never what it said."""
    record = hint.get("log_record")
    where = [str(event.get("logger") or getattr(record, "name", "") or "log")]
    function = getattr(record, "funcName", None)
    line = getattr(record, "lineno", None)
    if function:
        where.append(str(function))
    if line:
        where.append(str(line))
    return {"message": ":".join(where)}


def _request(request: Any) -> dict[str, str] | None:
    if not isinstance(request, dict) or not isinstance(request.get("method"), str):
        return None
    return {"method": request["method"]}


def _span(span: Any) -> dict[str, Any] | None:
    if not isinstance(span, dict):
        return None
    kept = {k: v for k, v in span.items() if k in SPAN_KEYS}
    op = str(kept.get("op") or "")
    if op not in SPAN_DESCRIBED_OPS:
        kept.pop("description", None)
    elif op == "http.client" and isinstance(kept.get("description"), str):
        method, _, url = kept["description"].partition(" ")
        kept["description"] = f"{method} {_strip_query(url)}".strip()
    return kept


def scrub_event(event: Event, hint: Hint) -> Event:
    """Sentry's ``before_send``: keep the allowlisted fields of an error or log event."""
    kept: Event = {k: v for k, v in event.items() if k in EVENT_KEYS}
    # None stops Sentry deriving an address, and a place, from the connection.
    kept["user"] = {"ip_address": None}
    if "exception" in kept:
        kept["exception"] = _exceptions(kept["exception"], hint)
    if "threads" in kept and isinstance(kept["threads"], dict):
        kept["threads"] = {"values": [
            {"id": t.get("id"), "crashed": t.get("crashed"), "current": t.get("current"),
             "stacktrace": _frames(t.get("stacktrace"))}
            for t in kept["threads"].get("values") or [] if isinstance(t, dict)
        ]}
    if "logentry" in kept or "log_record" in hint:
        kept["logentry"] = _logentry(event, hint)
    if "request" in kept:
        kept["request"] = _request(kept["request"])
    if isinstance(kept.get("contexts"), dict):
        kept["contexts"] = {k: v for k, v in kept["contexts"].items() if k in CONTEXT_KEYS}
        trace = kept["contexts"].get("trace")
        if isinstance(trace, dict):
            kept["contexts"]["trace"] = {k: v for k, v in trace.items() if k in SPAN_KEYS}
    if isinstance(kept.get("tags"), dict):
        kept["tags"] = {k: v for k, v in kept["tags"].items() if k in TAG_KEYS}
    if "breadcrumbs" in kept:
        crumbs = kept["breadcrumbs"].get("values") if isinstance(kept["breadcrumbs"], dict) else kept["breadcrumbs"]
        kept["breadcrumbs"] = {"values": [c for c in (scrub_breadcrumb(b, {}) for b in crumbs or []) if c]}
    if "spans" in kept:
        kept["spans"] = [s for s in (_span(s) for s in kept["spans"] or []) if s]
    if "transaction" in kept:
        kept["transaction"] = _strip_query(kept["transaction"]) if "://" in str(kept["transaction"]) \
            else str(kept["transaction"]).partition("?")[0]
    return kept


def scrub_transaction(event: Event, hint: Hint) -> Event:
    """Sentry's ``before_send_transaction``: the same allowlist, applied to a trace."""
    return scrub_event(event, hint)


def scrub_breadcrumb(crumb: Any, hint: Hint) -> dict[str, Any] | None:
    """Sentry's ``before_breadcrumb``: what happened, never what was said."""
    if not isinstance(crumb, dict):
        return None
    if crumb.get("category") in ("log", "logging") or crumb.get("type") == "log":
        return None  # a log line's text is content; its location is in the event's stack
    kept = {k: v for k, v in crumb.items() if k in BREADCRUMB_KEYS}
    data = crumb.get("data")
    if isinstance(data, dict):
        safe = {k: v for k, v in data.items() if k in BREADCRUMB_DATA_KEYS and isinstance(v, (int, str))}
        if safe:
            kept["data"] = safe
    return kept


def sentry_options() -> dict[str, Any]:
    """Keyword arguments every component passes to ``sentry_sdk.init``.

    Auto-enabling integrations are off. Integrations stay the caller's: each must turn Loguru breadcrumbs and the
    stdlib logging integration off (``LoguruIntegration(level=None,
    sentry_logs_level=None)``, ``LoggingIntegration(level=None,
    event_level=None)``).
    """
    return {
        "send_default_pii": False,
        "include_local_variables": False,
        "max_request_body_size": "never",
        "enable_logs": False,
        "attach_stacktrace": False,
        # No integration switches itself on because a library is installed: the
        # OpenAI one records prompts and completions, the database ones record
        # queries. Each component lists the integrations it wants.
        "auto_enabling_integrations": False,
        "before_send": scrub_event,
        "before_send_transaction": scrub_transaction,
        "before_breadcrumb": scrub_breadcrumb,
    }


def pseudonym(key: bytes, value: str) -> str:
    """A stable, one-way stand-in for ``value``: HMAC-SHA256 under ``key``, 32 hex digits.

    Whoever holds the pseudonyms but not the key cannot recover ``value`` or
    link it to a pseudonym made under another key.
    """
    if len(key) < 32:
        raise ValueError("a pseudonym key must be at least 32 bytes")
    return hmac.new(key, value.encode("utf-8"), hashlib.sha256).hexdigest()[:32]
