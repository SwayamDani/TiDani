"""E12 — after everything else has run: no service hit an unhandled error.

Runs last (pytest collects files in name order). Every earlier test, including
the input fuzzing (E10, E11), leaves its trace in the services' logs; this
reads them. Expected failures are coded and deliberate (an LLM that refuses in
E7, an over-long prompt); what must never appear is a 5xx, an exception that
escaped a handler, a session that ended as ``internal``, or a panic.
"""

from __future__ import annotations

import re

import pytest

from tests.conftest import Stack

pytestmark = pytest.mark.e2e

UNHANDLED = {
    "workers": [
        # An exception that escaped a Worker, and the Durable Objects' own failure logs.
        re.compile(r"✘ \[ERROR\]"),
        re.compile(r"Uncaught"),
        re.compile(r'"code":"internal"'),
        re.compile(r'"event":"(user_question_failed|query_pipeline_failed)"'),
    ],
    "aligner-a": [
        # The Rust node: a failed retrieval (node/crates/relay/src/retrieval.rs) and a panic.
        re.compile(r"relay: retrieve failed"),
        re.compile(r"panicked at"),
    ],
    "aligner-b": [
        # The Rust node: a failed retrieval (node/crates/relay/src/retrieval.rs) and a panic.
        re.compile(r"relay: retrieve failed"),
        re.compile(r"panicked at"),
    ],
}


# `wrangler dev` forwards a secondary Worker's log lines over a tail session, which can lose a
# race with the end of the request that logged. Its own plumbing, and only under wrangler dev:
# the request itself is unharmed, and nothing else may pass.
DEV_TAIL_RACE = re.compile(r"trace-stream\.c\+\+:\d+: disconnected: jsg\.Error: The destination execution context for this tail session was canceled")


# A refused socket (opened, then closed at once with a code and a reason, as a browser is told why
# it was refused) is answered with a 101 and closed before the browser has read the close frame.
# Under `wrangler dev` the eyeball dropping the connection after that surfaces as an "Uncaught
# Error: Network connection lost" on the line right after the 101. Only that pairing is let
# through: any such error that does not follow a socket's 101 still fails the run.
REFUSED_SOCKET_DROP = re.compile(r"Uncaught Error: Network connection lost")
SOCKET_101 = re.compile(r"GET \S+ 101 Switching Protocols")


def unhandled(lines: list[str], patterns: list[re.Pattern[str]]) -> list[str]:
    found: list[str] = []
    previous = ""
    for line in lines:
        if any(p.search(line) for p in patterns) and not DEV_TAIL_RACE.search(line):
            if not (REFUSED_SOCKET_DROP.search(line) and SOCKET_101.search(previous)):
                found.append(line)
            continue
        # The last line that says something (the service prefix alone is blank).
        if line.split("] ", 1)[-1].strip() not in ("", line.strip()):
            previous = line
    return found


# Terminal colours, in case a process paints its errors anyway: "✘ [ERROR]" must match.
ANSI = re.compile(r"\x1b\[[0-9;]*m")


@pytest.mark.parametrize("service", sorted(UNHANDLED))
def test_e12_no_service_hit_an_unhandled_error(stack: Stack, service: str) -> None:
    lines = ANSI.sub("", stack.logs(service)).splitlines()
    found = unhandled(lines, UNHANDLED[service])
    assert not found, f"{service}: {len(found)} unhandled error(s), e.g.\n" + "\n".join(found[:10])
