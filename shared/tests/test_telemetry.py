"""The telemetry allowlist: what may reach Sentry and analytics (P6.1, P6.3)."""

from __future__ import annotations

import logging
from typing import Any

import pytest

from swarm_contracts.telemetry import pseudonym, scrub_breadcrumb, scrub_event, sentry_options

SECRET = "CANARY-quarterly-loss-7f3a"


class _Coded(Exception):
    code = "llm_unavailable"


def _exc_info(exc: BaseException) -> tuple[type[BaseException], BaseException, None]:
    return (type(exc), exc, None)


def _exception_event(*values: dict[str, Any]) -> dict[str, Any]:
    return {"event_id": "e", "level": "error", "exception": {"values": list(values)}}


def _value(type_: str, value: str = SECRET) -> dict[str, Any]:
    return {
        "type": type_, "module": "builtins", "value": value,
        "mechanism": {"type": "generic", "handled": False, "data": {"leak": SECRET}},
        "stacktrace": {"frames": [{
            "filename": "a.py", "function": "f", "lineno": 3, "in_app": True,
            "vars": {"prompt": SECRET}, "context_line": "x = 1",
        }]},
    }


def test_an_exception_keeps_its_type_and_frames_but_not_its_message() -> None:
    event = scrub_event(_exception_event(_value("ValueError")), {"exc_info": _exc_info(ValueError(SECRET))})
    assert SECRET not in repr(event)
    value = event["exception"]["values"][0]
    assert value["type"] == "ValueError"
    assert value["value"] == ""
    assert value["stacktrace"]["frames"][0] == {
        "filename": "a.py", "function": "f", "lineno": 3, "in_app": True, "context_line": "x = 1",
    }
    assert value["mechanism"] == {"type": "generic", "handled": False}


def test_an_exception_with_a_code_reports_the_code() -> None:
    event = scrub_event(_exception_event(_value("_Coded")), {"exc_info": _exc_info(_Coded(SECRET))})
    assert event["exception"]["values"][0]["value"] == "code=llm_unavailable"


def test_an_http_error_reports_its_status() -> None:
    class Response:
        status_code = 503

    class HTTPStatusError(Exception):
        response = Response()

    event = scrub_event(_exception_event(_value("HTTPStatusError")),
                        {"exc_info": _exc_info(HTTPStatusError(f"Server error for url https://llm/v1?q={SECRET}"))})
    assert event["exception"]["values"][0]["value"] == "status_code=503"
    assert SECRET not in repr(event)


def test_a_chained_exception_is_matched_cause_first() -> None:
    try:
        try:
            raise KeyError(SECRET)
        except KeyError as cause:
            raise _Coded(SECRET) from cause
    except _Coded as exc:
        raised = exc
    event = scrub_event(_exception_event(_value("KeyError"), _value("_Coded")), {"exc_info": _exc_info(raised)})
    assert [v["value"] for v in event["exception"]["values"]] == ["", "code=llm_unavailable"]


def test_a_log_event_keeps_where_it_was_logged_not_what_it_said() -> None:
    record = logging.LogRecord("orchestrator", logging.ERROR, "a.py", 42, f"failed on {SECRET}", (), None,
                               func="run")
    event = scrub_event(
        {"logger": "orchestrator", "level": "error", "logentry": {"message": f"failed on {SECRET}", "params": [SECRET]}},
        {"log_record": record},
    )
    assert event["logentry"] == {"message": "orchestrator:run:42"}


def test_unknown_and_content_fields_are_dropped() -> None:
    event = scrub_event({
        "event_id": "e", "extra": {"prompt": SECRET}, "user": {"email": SECRET}, "message": SECRET,
        "request": {"method": "POST", "url": f"https://h/users/{SECRET}/teams?token={SECRET}", "data": SECRET,
                    "headers": {"Authorization": SECRET}, "cookies": SECRET, "query_string": SECRET},
        "contexts": {"runtime": {"name": "CPython"}, "state": {"prompt": SECRET},
                     "trace": {"trace_id": "t", "op": "http.server", "data": {"q": SECRET}}},
        "tags": {"environment": "e2e", "query": SECRET},
        "a_new_sdk_field": SECRET,
    }, {})
    assert SECRET not in repr(event)
    assert event["request"] == {"method": "POST"}
    assert event["contexts"] == {"runtime": {"name": "CPython"}, "trace": {"trace_id": "t", "op": "http.server"}}
    assert event["tags"] == {"environment": "e2e"}


def test_spans_keep_operations_not_data() -> None:
    event = scrub_event({"type": "transaction", "transaction": f"/relay/ws?prompt={SECRET}", "spans": [
        {"op": "http.client", "description": f"POST https://user:{SECRET}@llm/v1/chat?k={SECRET}",
         "data": {"body": SECRET}},
        {"op": "llm.generate", "description": SECRET},
        {"op": "db", "description": "SELECT * FROM t WHERE id = $1"},
    ]}, {})
    assert SECRET not in repr(event)
    assert event["transaction"] == "/relay/ws"
    assert event["spans"] == [
        {"op": "http.client", "description": "POST https://llm/v1/chat"},
        {"op": "llm.generate"},
        {"op": "db", "description": "SELECT * FROM t WHERE id = $1"},
    ]


def test_breadcrumbs_keep_what_happened() -> None:
    assert scrub_breadcrumb({"type": "log", "category": "log", "message": SECRET}, {}) is None
    assert scrub_breadcrumb({"category": "logging", "message": SECRET}, {}) is None
    crumb = scrub_breadcrumb({"type": "http", "category": "httplib", "level": "info", "message": SECRET,
                              "data": {"url": f"https://h/?q={SECRET}", "method": "GET", "status_code": 200}}, {})
    assert crumb == {"type": "http", "category": "httplib", "level": "info",
                     "data": {"method": "GET", "status_code": 200}}


def test_breadcrumbs_inside_an_event_are_scrubbed_too() -> None:
    event = scrub_event({"breadcrumbs": {"values": [{"category": "log", "message": SECRET},
                                                    {"category": "query", "message": SECRET}]}}, {})
    assert event["breadcrumbs"] == {"values": [{"category": "query"}]}


def test_the_options_turn_off_every_content_source() -> None:
    options = sentry_options()
    assert options["send_default_pii"] is False
    assert options["include_local_variables"] is False
    assert options["max_request_body_size"] == "never"
    assert options["enable_logs"] is False
    assert options["auto_enabling_integrations"] is False  # e.g. the OpenAI integration records prompts
    assert options["before_send"] is scrub_event


def test_a_pseudonym_is_stable_one_way_and_keyed() -> None:
    key, other = b"k" * 32, b"o" * 32
    assert pseudonym(key, "user-1") == pseudonym(key, "user-1")
    assert pseudonym(key, "user-1") != pseudonym(key, "user-2")
    assert pseudonym(key, "user-1") != pseudonym(other, "user-1")
    assert "user-1" not in pseudonym(key, "user-1")
    with pytest.raises(ValueError):
        pseudonym(b"short", "user-1")


def test_an_event_names_neither_the_machine_nor_where_it_is() -> None:
    event = scrub_event({**_exception_event(_value("ValueError")), "server_name": "someones-laptop"}, {})
    assert "server_name" not in event
    assert event["user"] == {"ip_address": None}
