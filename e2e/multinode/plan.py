"""Decisions of tests.py that need no network, kept here so test_plan.py can check them offline.

Only the standard library: importing this must not touch staging, the fleet root or the state file.
"""
from __future__ import annotations

from collections.abc import Awaitable, Callable, Mapping
from typing import Protocol

# Test E's temporary computers are named tmpnode-<stage>: this prefix is what identifies them.
TMP_PREFIX = "tmpnode-"
# Routing only chooses among more than this many eligible nodes (README.md).
ROUTING_MIN_NODES = 8


def stage_plan(eligible: int) -> dict:
    """What a stage runs, from its count of eligible nodes: `tests.py <stage> C:auto E:auto`.

    C "off" is the control run for routing, so it only means something where routing chooses
    (more than 8 nodes). E profile-word-edit waits 11 minutes, so only that stage waits.
    """
    big = eligible > ROUTING_MIN_NODES
    return {"c": (15, 50, 15) if big else (0, 5, 0), "e_wait": big}


def tmp_leftovers(listed: list[dict], state_nodes: Mapping[str, dict]) -> list[str]:
    """Temporary computers an earlier run left, by name: on staging or only in the state file."""
    names = [x["name"] for x in listed if x["name"].startswith(TMP_PREFIX)]
    return names + [n for n in state_nodes if n.startswith(TMP_PREFIX) and n not in names and not state_nodes[n].get("removed")]


def rm_member_email(tag: str, stage: str, stamp: int) -> str:
    """A new sign-up address for D remove-member, unique to this run.

    Removing the member deletes the account, and an address signs up once, so every run needs its
    own. Staging's allowlist takes any `@resend.dev` address."""
    return f"delivered+{tag}-rm-{stage}-{stamp}@resend.dev"


class TmpOps(Protocol):
    """What test E's temporary computer needs from the API and the machine; tests fake it."""

    def list_nodes(self) -> list[dict]: ...
    def remove(self, name: str) -> int: ...  # POST /relay/nodes/<name>/remove -> status code
    def stop(self, name: str) -> None: ...
    def add(self, name: str, member: str | None) -> None: ...  # member: owner to register the new computer to


async def with_tmpnode(
    name: str, ops: TmpOps, state_nodes: dict, body: Callable[[], Awaitable[None]],
    after_cleanup: Callable[[], None] | None = None,
) -> None:
    """Clear earlier temporary computers, add `name`, run `body`, and always remove `name` again.

    `after_cleanup` runs once the leftovers are gone and before `name` is added: the place to take a baseline
    (a count that the leftovers would otherwise inflate).

    Idempotent: a computer already gone (404) is fine. Never picks "the newest"; only names with TMP_PREFIX.
    """
    spare = None
    for old in tmp_leftovers(ops.list_nodes(), state_nodes):
        ops.stop(old)
        code = ops.remove(old)
        if code >= 300 and code != 404:
            raise SystemExit(f"could not remove the earlier temporary computer {old}: {code}")
        if old in state_nodes:
            spare = spare or state_nodes[old]["member"]
            state_nodes[old]["removed"] = True
    # A removed computer's owner is still a member: register the new one to them, not a new sign-up.
    spare = spare or next((v["member"] for k, v in state_nodes.items() if k.startswith(TMP_PREFIX)), None)
    if after_cleanup is not None:
        after_cleanup()
    ops.add(name, spare)
    try:
        await body()
    finally:
        ops.stop(name)
        ops.remove(name)
